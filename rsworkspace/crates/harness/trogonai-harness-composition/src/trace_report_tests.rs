use std::num::NonZeroU64;
use std::time::Duration;

use trogonai_harness_gateway::CallOrigin;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy};
use trogonai_harness_host::private_file::MemoryPrivateFiles;
use trogonai_harness_tooling::{ToolCallOutcome, TracedToolCall};
use trogonai_harness_types::{
    HttpStatus, InterruptedHistoryTurn, ToolCall, ToolCallId, ToolName, TurnTokens, UserTurn,
};

use super::*;
use std::sync::Arc;
use trogonai_harness_agent::compaction_trace::{CompactionJournal, SessionTraceJournal};
use trogonai_harness_agent::model_cache_runtime::ModelCacheRuntime;
use trogonai_harness_agent::model_cache_runtime::ModelCacheTraceFailure;
use trogonai_harness_agent::worker_runtime::WorkerRuntime;
use trogonai_harness_auth::{CatalogAccess, CatalogPublicOnly};
use trogonai_harness_gateway::FailureCategory;
use trogonai_harness_gateway::{CapabilityResolver, CatalogTrail, ModelCatalogJournal};
use trogonai_harness_output::compaction_activity::Origin;

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("valid tool name")
}

fn call_id() -> ToolCallId {
    ToolCallId::new("q-call").expect("valid call id")
}

#[test]
fn session_title_summary_reports_running_attempt_and_masks_cached_title() {
    let text = write_session_title_summary(&SessionTitleSummary {
        setting_enabled: Some(true),
        title: Some("API_KEY=abcdefghijklmnop"),
        running: Some(RunningTitleGeneration {
            session_id: "session",
            model: "provider/title-model",
            elapsed_ms: Some(42),
        }),
        last: None,
    });
    assert!(text.contains("setting: true"));
    assert!(text.contains("title: API_KEY=[redacted]"));
    assert!(text.contains("generation: status=running session=session model=provider/title-model elapsed=42ms"));
    assert!(!text.contains("abcdefghijklmnop"));
}

#[test]
fn tool_errors_are_printed_first_and_obvious_secrets_are_masked() {
    let calls = [
        TracedToolCall::finished(
            call_id(),
            &tool("read_file"),
            UNIX_EPOCH + Duration::from_secs(1),
            Duration::from_millis(7),
            ToolCallOutcome::Succeeded,
            r#"{"path":"README.md"}"#,
            "read ok",
        ),
        TracedToolCall::finished(
            call_id(),
            &tool("run_command"),
            UNIX_EPOCH + Duration::from_secs(2),
            Duration::from_millis(9),
            ToolCallOutcome::ToolFailed,
            "AI_GATEWAY_API_KEY=abcdefghijklmnop",
            "PASSWORD=abcdefghijklmnop",
        ),
    ];
    let mut diagnostics = SessionDiagnostics::new();
    for call in calls {
        diagnostics.record_tool_call(call);
    }
    let text = write_tool_calls_summary(&diagnostics);
    assert!(text.find("run_command").unwrap() < text.find("read_file").unwrap());
    assert!(text.contains("call_id=q-call"));
    assert!(text.contains("AI_GATEWAY_API_KEY=[redacted]"));
    assert!(text.contains("PASSWORD=[redacted]"));
    assert!(!text.contains("abcdefghijklmnop"));
}

#[test]
fn successful_tools_use_one_compact_result_preview() {
    let call = TracedToolCall::finished(
        call_id(),
        &tool("read_file"),
        UNIX_EPOCH,
        Duration::from_millis(1),
        ToolCallOutcome::Succeeded,
        "{}",
        "<content>\n# trogonai\n\nlong body\n</content>",
    );
    let mut diagnostics = SessionDiagnostics::new();
    diagnostics.record_tool_call(call);
    let text = write_tool_calls_summary(&diagnostics);
    assert!(text.contains("result_preview: # trogonai"));
    assert!(!text.contains("long body"));
}

#[test]
fn web_fetch_payloads_never_enter_the_report() {
    let call = TracedToolCall::finished(
        call_id(),
        &tool("web_fetch"),
        UNIX_EPOCH,
        Duration::from_millis(1),
        ToolCallOutcome::Succeeded,
        r#"{"url":"https://example.test"}"#,
        "FETCHED_PAGE_SECRET_RAW",
    );
    let mut diagnostics = SessionDiagnostics::new();
    diagnostics.record_tool_call(call);
    let text = write_tool_calls_summary(&diagnostics);
    assert!(text.contains("name=web_fetch"));
    assert!(!text.contains("example.test"));
    assert!(!text.contains("FETCHED_PAGE_SECRET_RAW"));
}

#[test]
fn network_diagnostics_include_shape_and_origin_without_payload_content() {
    let call = TracedNetworkCall::new(
        NetworkCallKind::Gateway,
        UNIX_EPOCH + Duration::from_secs(5),
        Duration::from_millis(17),
    )
    .asking("rust/provider-model")
    .answered(HttpStatus::new(400), 91)
    .spending(TurnTokens::default())
    .diagnosed(
        Some("path=prompt.0.content expected=string received=array"),
        "bytes=123 prompt_count=1 content=array",
    )
    .from(CallOrigin {
        turn: NonZeroU64::new(12),
        step: NonZeroU64::new(34),
        subagent: None,
    });
    let mut diagnostics = SessionDiagnostics::new();
    diagnostics.record_network_call(call);
    let text = write_network_calls_summary(&diagnostics);
    assert!(text.contains("status=400"));
    assert!(text.contains("turn=12 step=34"));
    assert!(text.contains("gateway_schema="));
    assert!(text.contains("request_shape="));
    assert!(!text.contains("SECRET_RAW_PROMPT"));
}

#[test]
fn render_events_summary_reports_retained_capacity_and_kind() {
    assert_eq!(
        write_render_events_summary(&[]),
        "\n## Recent Renderer Events\nInternal rendering decisions, not terminal readback. Idle and same-row updates are omitted.\n(none recorded)\n"
    );

    let mut trace = trogonai_harness_agent::render_metrics::RenderTrace::new();
    trace.record(
        trogonai_harness_agent::render_metrics::Kind::Resize,
        0,
        "old=80x24 new=100x30",
    );
    let text = write_render_events_summary(trace.events());
    assert!(text.contains("## Recent Renderer Events"));
    assert!(text.contains("retained=1 capacity=256 overwritten_before=0"));
    assert!(text.contains("seq=1 kind=resize old=80x24 new=100x30"));
}

#[test]
fn the_model_catalog_section_lists_a_catalog_load_and_a_capability_lookup_miss() {
    let journal = SessionTraceJournal::new(SessionDiagnostics::new());
    let clock = Arc::new(FixedClock::new());
    let mut cache =
        ModelCacheRuntime::new("/v1/models", Arc::clone(&clock) as Arc<dyn Clock>).with_trail(CatalogTrail::new(
            Arc::clone(&journal) as Arc<dyn ModelCatalogJournal>,
            Arc::clone(&clock) as Arc<dyn Clock>,
        ));
    cache.adopt_owned_catalog(CatalogAccess::PublicOnly(CatalogPublicOnly::NoCredential), Vec::new());
    let model = ModelId::new("provider/unlisted").expect("a model id");
    cache.resolve(&model).expect("resolves");
    let state = write_model_catalog_state(Some(&cache.trace_snapshot()), Some((&model, &cache.available(&model))));

    let diagnostics = journal.lock();
    let report = build_trace_report(
        UNIX_EPOCH,
        &empty_summary(),
        &diagnostics,
        Sections {
            model_catalog_state: &state,
            ..Sections::default()
        },
    );

    assert!(report.contains("## Model Catalog\nstate=ready entries=0\n"), "{report}");
    assert!(
        report.contains("selected_model=provider/unlisted image_input=unknown"),
        "{report}"
    );
    assert!(report.contains("detail=outcome=adopted entries=0"), "{report}");
    assert!(
        report.contains("event=lookup failed=false detail=outcome=missing_entry model=provider/unlisted"),
        "{report}"
    );
    assert!(!report.contains("(none recorded)\n\n## Session Title"), "{report}");
    assert!(
        report.contains("- no obvious errors captured"),
        "a missing catalog entry is informational and must not enter Problems:\n{report}"
    );
}

#[test]
fn the_model_catalog_state_names_a_failed_cache_with_its_failure_detail() {
    let cache = ModelCacheTrace {
        state: "failed",
        entries: 0,
        since_last_attempt: Some(std::time::Duration::from_secs(12)),
        failure: Some(ModelCacheTraceFailure {
            category: FailureCategory::Transport,
            retryable: true,
            http_status: Some(trogonai_harness_types::HttpStatus::new(503)),
            anonymous_fallback: true,
        }),
    };

    let text = write_model_catalog_state(Some(&cache), None);

    assert_eq!(
        text,
        "state=failed entries=0 last_attempt=12s ago failure=transport retryable=true status=503 anonymous_fallback=true\n"
    );
}

fn empty_summary() -> Summary<'static> {
    Summary {
        version: "0.0.0",
        revision: "",
        platform: "test",
        build: "debug",
        model: "rust/test1",
        fast_mode: false,
        permission_mode: "ask",
        sandbox: "none",
        workspace: "/workspace",
    }
}

/// Drives a real, unsettled compaction through [`trogonai_harness_agent::worker_runtime::WorkerRuntime`]
/// into the same [`trogonai_harness_agent::compaction_trace::SessionTraceJournal`] production wiring
/// installs, then renders the report `finish_trace` builds from it. This is the wiring
/// `finish_trace` used to skip by handing [`build_trace_report`] a fresh, empty
/// `SessionDiagnostics` on every call; nothing recorded through a real journal ever reached it.
#[test]
fn a_real_unsettled_compaction_names_itself_in_the_rendered_trace_report_instead_of_none_recorded() {
    let tracer = trogonai_harness_host::trace::Tracer::disabled();
    let journal = SessionTraceJournal::new(SessionDiagnostics::new());
    let mut worker = WorkerRuntime::new();
    worker.set_compaction_journal(std::sync::Arc::clone(&journal) as std::sync::Arc<dyn CompactionJournal>);

    let route = trogonai_harness_agent::prompt_queue::PromptRoute {
        model: trogonai_harness_types::ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id"),
        authorization: trogonai_harness_types::gateway::Credential::new("secret")
            .expect("a non-empty credential")
            .into(),
        credential_source: None,
    };
    let permission = trogonai_harness_agent::prompt_queue::PermissionSnapshot {
        mode: trogonai_harness_contracts::permission::PermissionMode::Auto,
    };
    worker
        .enqueue_prompt(
            trogonai_harness_agent::prompt_queue::QueuedPrompt::new("summarize the repository", route, permission),
            &tracer,
        )
        .expect("an open runtime accepts a prompt");
    let taken = worker
        .try_take_next_prompt(&tracer)
        .expect("the prompt just enqueued is waiting");
    worker.begin_compaction_activity(Origin::Automatic, Some(taken.turn_id), UnixMillis::new(0));

    // The turn ends with the compaction still active and unsettled; the real abort
    // path in `WorkerRuntime::finish_processing` records the breadcrumb.
    worker.finish_processing(&tracer);

    let diagnostics = journal.lock();
    let report = build_trace_report(UNIX_EPOCH, &empty_summary(), &diagnostics, Sections::default());
    assert!(
        report.contains("unsettled operation"),
        "the Context Compaction section should name the real event instead of staying empty:\n{report}"
    );
    assert!(
        !report.contains("## Context Compaction\n(none recorded)"),
        "a session with a real compaction must not render the empty placeholder:\n{report}"
    );
}

/// The other half of the same guarantee: a session where nothing ever recorded a
/// compaction still renders the literal `(none recorded)` placeholder. The fix above
/// makes a populated journal show up; it must not also make an empty one lie the other
/// way by fabricating rows, or make it render nothing at all.
#[test]
fn a_session_with_no_compactions_still_renders_the_literal_none_recorded_placeholder() {
    let journal = SessionTraceJournal::new(SessionDiagnostics::new());
    let diagnostics = journal.lock();
    let report = build_trace_report(UNIX_EPOCH, &empty_summary(), &diagnostics, Sections::default());
    assert!(
        report.contains("## Context Compaction\n(none recorded)"),
        "an untouched session should still render the placeholder text, not zero lines:\n{report}"
    );
}

#[test]
fn network_summary_reports_model_calls_apart_from_the_requests_they_took() {
    let mut diagnostics = SessionDiagnostics::new();
    let in_turn = CallOrigin {
        turn: NonZeroU64::new(1),
        step: NonZeroU64::new(1),
        subagent: None,
    };
    let gateway = |seconds| {
        TracedNetworkCall::new(
            NetworkCallKind::Gateway,
            UNIX_EPOCH + Duration::from_secs(seconds),
            Duration::from_millis(100),
        )
    };
    diagnostics.record_network_call(
        gateway(1)
            .from(in_turn)
            .serving(ModelPurpose::Agent)
            .answered(HttpStatus::new(429), 0),
    );
    diagnostics.record_network_call(
        gateway(2)
            .from(in_turn)
            .serving(ModelPurpose::Agent)
            .nth_attempt(std::num::NonZeroU32::MIN.saturating_add(1)),
    );
    diagnostics.record_network_call(gateway(3).from(in_turn).serving(ModelPurpose::PermissionReview));

    let text = write_network_calls_summary(&diagnostics);
    assert!(
        text.contains("model: model_calls=2 model_requests=3 agent=1 permission_review=1\n"),
        "{text}"
    );
    assert!(
        text.contains(
            "turn 1: calls=3 errors=1 total_time=0s model_calls=2 model_requests=3 agent=1 permission_review=1"
        ),
        "{text}"
    );
    assert!(text.contains(" attempt=2 "), "{text}");
    assert!(text.contains(" purpose=permission_review "), "{text}");
}

#[test]
fn network_summary_distinguishes_window_from_session_and_reports_turn_eviction() {
    let mut diagnostics = SessionDiagnostics::new();
    let total = trogonai_harness_gateway::TRACE_CAPACITY as u64 + 2;
    for index in 0..total {
        let mut call = TracedNetworkCall::new(
            NetworkCallKind::Gateway,
            UNIX_EPOCH + Duration::from_secs(index + 1),
            Duration::from_millis(100),
        )
        .from(CallOrigin {
            turn: NonZeroU64::new(if index < 2 { 1 } else { 2 }),
            step: None,
            subagent: None,
        });
        if index == 0 {
            call = call.answered(HttpStatus::new(500), 0);
        }
        diagnostics.record_network_call(call);
    }

    let text = write_network_calls_summary(&diagnostics);
    assert!(text.contains(&format!(
        "session: calls={total} ok={} errors=1 total_time=3s",
        total - 1
    )));
    assert!(text.contains(&format!(
        "coverage: window holds only the last {} of {total} calls, oldest retained ",
        trogonai_harness_gateway::TRACE_CAPACITY
    )));
    assert!(text.contains("run with TROGONAI_AGENT_TRACE_LOG for a complete transport record"));
    assert!(text.contains("turn 1: calls=2 errors=1"));
    assert!(text.contains("turn 2: calls=32 errors=0"));

    diagnostics.clear();
    for turn in 1..=trogonai_harness_gateway::TURN_ROLLUP_CAPACITY as u64 + 2 {
        diagnostics.record_network_call(
            TracedNetworkCall::new(
                NetworkCallKind::Gateway,
                UNIX_EPOCH + Duration::from_secs(turn),
                Duration::ZERO,
            )
            .from(CallOrigin {
                turn: NonZeroU64::new(turn),
                step: None,
                subagent: None,
            }),
        );
    }
    let text = write_network_calls_summary(&diagnostics);
    assert!(text.contains("turns: most recent 16 shown, 2 older evicted"));
    assert!(!text.contains("  turn 1:"));
    assert!(text.contains("  turn 18:"));
}

#[test]
fn tool_summary_reports_lifetime_outcomes_after_window_eviction() {
    let mut diagnostics = SessionDiagnostics::new();
    let total = trogonai_harness_tooling::TRACE_CAPACITY as u64 + 2;
    for index in 0..total {
        diagnostics.record_tool_call(TracedToolCall::finished(
            call_id(),
            &tool("read_file"),
            UNIX_EPOCH,
            Duration::from_millis(1_000),
            if index == 0 {
                ToolCallOutcome::Rejected
            } else {
                ToolCallOutcome::Succeeded
            },
            "{}",
            "ok",
        ));
    }

    let text = write_tool_calls_summary(&diagnostics);
    assert!(text.contains(&format!(
            "session: calls={total} succeeded={} rejected=1 command_failed=0 tool_failed=0 runtime_failed=0 total_time={total}s",
            total - 1
        )));
    assert!(text.contains(&format!(
        "coverage: window holds only the last {} of {total} tool calls; full results persist in the session directory",
        trogonai_harness_tooling::TRACE_CAPACITY
    )));

    diagnostics.clear();
    diagnostics.record_tool_call(TracedToolCall::finished(
        call_id(),
        &tool("read_file"),
        UNIX_EPOCH,
        Duration::ZERO,
        ToolCallOutcome::Succeeded,
        "{}",
        "ok",
    ));
    assert!(
        write_tool_calls_summary(&diagnostics).contains("coverage: complete (window holds every recorded tool call)")
    );
}

#[test]
fn report_file_is_private_randomized_markdown() {
    let files = MemoryPrivateFiles::new();
    let clock = FixedClock::new();
    clock.advance(Duration::from_secs(1_700_000_000));
    let entropy = FixedEntropy::repeating([1, 2, 3, 4, 5, 6]);
    let path = futures_executor::block_on(write_trace_report_file(
        &files,
        &clock,
        &entropy,
        Path::new("/tmp"),
        "hello\n",
    ))
    .expect("private report is written");
    assert!(path.to_string_lossy().contains("trogonai-trace-"));
    assert_eq!(path.extension().and_then(|value| value.to_str()), Some("md"));
    assert_eq!(files.written(&path), Some(b"hello\n".to_vec()));
}

#[test]
fn last_shutdown_section_renders_missing_unreadable_and_recorded_reports() {
    assert!(write_last_shutdown_section(None).contains("(none recorded)"));
    assert!(write_last_shutdown_section(Some("not-json")).contains("(last shutdown report unreadable)"));

    let encoded = encode_last_shutdown_report(
        1_700_000_000_000,
        42,
        &[
            ShutdownStage {
                name: "cancel_active_turn",
                step_ms: 5,
                total_ms: 5,
            },
            ShutdownStage {
                name: "shutdown_complete",
                step_ms: 37,
                total_ms: 42,
            },
        ],
    );
    let text = write_last_shutdown_section(Some(&encoded));
    assert!(text.contains("total_ms=42"));
    assert!(text.contains("- cancel_active_turn step_ms=5"));
    assert!(text.contains("- shutdown_complete step_ms=37"));
    assert!(text.contains(" recorded="));
}

#[test]
fn the_encoded_shutdown_report_keeps_its_exact_bytes_and_key_order() {
    let encoded = encode_last_shutdown_report(
        1_700_000_000_000,
        42,
        &[ShutdownStage {
            name: "cancel_active_turn",
            step_ms: 5,
            total_ms: 5,
        }],
    );
    assert_eq!(
        encoded,
        r#"{"version":1,"recorded_at_ms":1700000000000,"total_ms":42,"stages":[{"name":"cancel_active_turn","step_ms":5,"total_ms":5}]}"#
    );
}

#[test]
fn a_persisted_shutdown_report_past_the_bound_is_not_taken_in() {
    let full = vec![b' '; LAST_SHUTDOWN_REPORT_MAX_BYTES];
    assert_eq!(
        PersistedShutdownReport::from_read(&full).map(|report| report.as_str().len()),
        Some(LAST_SHUTDOWN_REPORT_MAX_BYTES)
    );
    let oversized = vec![b' '; LAST_SHUTDOWN_REPORT_MAX_BYTES + 1];
    assert_eq!(PersistedShutdownReport::from_read(&oversized), None);

    let garbled =
        PersistedShutdownReport::from_read(&[0xff, 0xfe]).expect("a small file is taken in whatever it holds");
    assert!(write_last_shutdown_section(Some(garbled.as_str())).contains("(last shutdown report unreadable)"));
}

#[test]
fn current_runtime_renderer_and_problem_sections_mask_sensitive_values() {
    let current = write_current_state_summary(&CurrentState {
        session_id: Some("r-session"),
        session_dir: Some("/tmp/PASSWORD=abcdefghijklmnop"),
        worker: Some(WorkerState {
            processing: true,
            queued: 2,
            pending_permission: Some("API_KEY=abcdefghijklmnop"),
            ..WorkerState::default()
        }),
        pending_questions: vec![("PASSWORD=abcdefghijklmnop", 3)],
        terminal: Some((120, 40)),
        ..CurrentState::default()
    });
    assert!(current.contains("session_id: r-session"));
    assert!(current.contains("worker: processing=true queued=2"));
    assert!(current.contains("[redacted]"));
    assert!(!current.contains("abcdefghijklmnop"));

    let problems = write_problems_summary(&[Problem {
        text: "tool failed PASSWORD=abcdefghijklmnop",
    }]);
    assert!(problems.contains("tool failed PASSWORD=[redacted]"));

    let renderer = write_renderer_state(&RendererState {
        layout: "cols=120 rows=40",
        shadow_grid: Some("cols=120 rows=40"),
        visible_rows: vec![(2, "TOKEN=abcdefghijklmnop")],
        ..RendererState::default()
    });
    assert!(renderer.contains("002: TOKEN=[redacted]"));
}

#[test]
fn runtime_permissions_and_subagent_sections_preserve_public_structure() {
    let runtime = write_runtime_context_summary(&RuntimeContext {
        term: Some("xterm"),
        background_tasks: vec![BackgroundTask {
            id: 7,
            state: "running",
            pid: "42",
            cwd: "/workspace",
            command: "cargo test",
            log: "/tmp/test.log",
            server_url: Some("http://127.0.0.1:3000"),
        }],
        mcp_loaded: true,
        mcp_servers: vec![McpServer {
            name: "docs",
            state: "ready",
            tool_count: 4,
            command: "docs-server",
            error: None,
        }],
        ..RuntimeContext::default()
    });
    assert!(runtime.contains("background_tasks (1)"));
    assert!(runtime.contains("mcp_servers (1)"));
    assert!(runtime.contains("docs state=ready tools=4"));

    let permissions = write_permissions_summary(&[SessionGrant::new("terminal", "cargo *")]);
    assert!(permissions.contains("terminal :: cargo *"));

    let subagents = write_subagents_summary(&[SubagentState {
        id: "agent-1",
        label: "review",
        status: "working",
        unread: 2,
        external_busy: true,
    }]);
    assert!(subagents.contains("status=working unread=2 external_busy=true"));
}

#[test]
fn interrupted_detail_uses_only_the_last_turn_and_truncates_arguments() {
    let mut interrupted = InterruptedHistoryTurn::cancelled(UserTurn::new("run it"));
    interrupted.tool_call = Some(ToolCall::local(
        ToolCallId::new("q-call").expect("valid id"),
        tool("terminal"),
        format!(r#"{{"command":"{}"}}"#, "x".repeat(1_500)),
    ));
    interrupted.completed_tool_names = vec![tool("read_file")];
    let history = vec![HistoryTurn::Interrupted(Box::new(interrupted))];
    let text = write_last_interrupted_detail(&history);
    assert!(text.contains("in_flight_tool: terminal"));
    assert!(text.contains("truncated"));
    assert!(text.contains("completed_tools (1): read_file"));
}
