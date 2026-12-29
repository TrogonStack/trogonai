//! Unit tests.

use super::*;
use trogonai_harness_types::skill_use::SkillUse;

fn span(span_id: u64, parent: Option<u64>) -> types::SpanPosition {
    types::SpanPosition {
        context: types::SpanContext {
            trace_id_high: 0x0102_0304_0506_0708,
            trace_id_low: 0x090a_0b0c_0d0e_0f10,
            span_id,
            trace_flags: 1,
        },
        parent,
    }
}

fn scope() -> types::Scope {
    types::Scope {
        session: Some("session-1".into()),
        turn: Some(3),
        step: Some(1),
        subagent: None,
    }
}

fn tool_call(tool: &str) -> types::TelemetryRecord {
    skill_call(tool, None)
}

fn skill_use(name: &str, resource: Option<&str>) -> types::SkillUse {
    types::SkillUse {
        name: name.into(),
        resource: resource.map(str::to_owned),
    }
}

fn skill_call(tool: &str, skill: Option<types::SkillUse>) -> types::TelemetryRecord {
    types::TelemetryRecord::ToolCall(types::ToolCall {
        span: span(7, Some(5)),
        scope: scope(),
        started_at: 1_700_000_000_000_000_000,
        duration_nanos: 2_000_000,
        tool: tool.into(),
        call_id: "call-1".into(),
        kind: types::ToolKind::Mcp,
        outcome: types::ToolOutcome::ToolFailed,
        skill,
    })
}

#[test]
fn a_skill_the_component_names_is_kept_only_when_a_skill_could_have_that_name() {
    let loaded = |skill: &str| match record_in(skill_call("skill", Some(skill_use(skill, None)))) {
        Some(TelemetryRecord::ToolCall(call)) => call.skill,
        _ => panic!("a tool call record"),
    };

    assert_eq!(loaded("code-review"), Some(SkillUse::loaded("code-review")));
    // A path names the machine it is on; the call is still reported, without it.
    assert_eq!(loaded("/home/dev/.trogonai-agent/skills/code-review"), None);
    assert_eq!(loaded(&"x".repeat(10_000)), None);
}

#[test]
fn a_skill_resource_the_component_names_is_kept_only_when_it_is_inside_the_skill() {
    let read = |resource: &str| match record_in(skill_call("skill", Some(skill_use("code-review", Some(resource))))) {
        Some(TelemetryRecord::ToolCall(call)) => call.skill,
        _ => panic!("a tool call record"),
    };

    assert_eq!(
        read("references/review_policy.md"),
        Some(SkillUse::reading("code-review", "references/review_policy.md"))
    );
    assert_eq!(
        read("references\\review_policy.md"),
        Some(SkillUse::reading("code-review", "references/review_policy.md")),
        "one separator throughout, whichever the skill was written with"
    );
    // A host path, or one that climbs out of the skill, drops the whole report:
    // the read reported under the skill's name alone would read as a load.
    assert_eq!(read("/home/dev/.ssh/id_ed25519"), None);
    assert_eq!(read("C:\\Users\\dev\\.ssh\\id_ed25519"), None);
    assert_eq!(read("../other-skill/SKILL.md"), None);
    assert_eq!(read("/"), None);
    assert_eq!(
        read(""),
        Some(SkillUse::loaded("code-review")),
        "an empty resource reads the skill's own file"
    );
}

#[test]
fn a_request_from_the_component_keeps_its_place_and_only_a_short_failure_name() {
    let record = types::TelemetryRecord::NetworkCall(types::NetworkCall {
        span: span(9, Some(7)),
        scope: scope(),
        started_at: 1_700_000_000_000_000_000,
        duration_nanos: 40_000_000,
        kind: types::NetworkCallKind::WebSearch,
        status: Some(502),
        failure: Some(format!("Upstream {}", "x".repeat(10_000))),
    });

    let Some(TelemetryRecord::NetworkCall(call)) = record_in(record) else {
        panic!("a network call record");
    };

    assert_eq!(
        call.span.parent.map(|parent| parent.to_string()),
        Some(format!("{:016x}", 7))
    );
    assert_eq!(call.kind, NetworkCallKind::WebSearch);
    assert_eq!(call.status, Some(502));
    assert_eq!(call.failure.as_deref(), Some("Upstream"));
}

#[test]
fn a_tool_call_from_the_component_keeps_its_place_in_the_trace() {
    let Some(TelemetryRecord::ToolCall(call)) = record_in(tool_call("read")) else {
        panic!("a tool call record");
    };

    assert_eq!(
        call.span.context.traceparent(),
        "00-0102030405060708090a0b0c0d0e0f10-0000000000000007-01"
    );
    assert_eq!(call.span.parent.map(SpanId::to_bytes), Some(5u64.to_be_bytes()));
    assert_eq!(call.scope.session.as_ref().map(SessionId::as_str), Some("session-1"));
    assert_eq!(call.scope.turn.map(NonZeroU64::get), Some(3));
    assert_eq!(call.tool.as_str(), "read");
    assert_eq!(call.duration, Duration::from_millis(2));
    assert_eq!(call.outcome, ToolOutcome::ToolFailed);
    assert_eq!(
        call.started_at.duration_since(UNIX_EPOCH).unwrap(),
        Duration::from_secs(1_700_000_000)
    );
}

#[test]
fn a_record_with_an_id_the_harness_never_mints_is_dropped() {
    assert!(record_in(tool_call("")).is_none());

    let types::TelemetryRecord::ToolCall(mut zero_span) = tool_call("read") else {
        unreachable!()
    };
    zero_span.span.context.span_id = 0;
    assert!(record_in(types::TelemetryRecord::ToolCall(zero_span)).is_none());

    let types::TelemetryRecord::ToolCall(mut zero_parent) = tool_call("read") else {
        unreachable!()
    };
    zero_parent.span.parent = Some(0);
    assert!(record_in(types::TelemetryRecord::ToolCall(zero_parent)).is_none());
}

#[test]
fn a_model_call_from_the_component_keeps_what_the_provider_reported() {
    let record = record_in(types::TelemetryRecord::ModelCall(types::ModelCall {
        span: span(9, Some(5)),
        scope: scope(),
        started_at: 1_000,
        duration_nanos: 5_000,
        first_output_at: Some(2_000),
        purpose: types::ModelPurpose::Compaction,
        attempt: 2,
        provider: Some("openai".into()),
        requested_model: "gpt".into(),
        response_model: None,
        response_id: Some("resp-1".into()),
        usage: Some(types::TokenUsage {
            input: Some(10),
            output: Some(4),
            cache_read: None,
            cache_write: None,
            reasoning: None,
            charged_micros: Some(12),
        }),
        finish_reason: Some("stop".into()),
        failure: Some(types::ModelCallFailure::RateLimited),
    }));
    let Some(TelemetryRecord::ModelCall(call)) = record else {
        panic!("a model call record");
    };

    assert_eq!(call.purpose, ModelPurpose::Compaction);
    assert_eq!(call.attempt, 2);
    assert_eq!(call.failure, Some(ModelCallFailure::RateLimited));
    let usage = call.usage.expect("usage");
    assert_eq!(usage.input_tokens, Some(10));
    assert_eq!(usage.cache_read_tokens, None);
    assert_eq!(usage.charged_micros, Some(12));
    assert_eq!(call.first_output_at, Some(unix(2_000)));
}

fn context_rule(path: &str) -> types::TelemetryRecord {
    types::TelemetryRecord::ContextRule(types::ContextRule {
        within: span(3, None).context,
        scope: scope(),
        at: 1_700_000_000_000_000_000,
        path: path.into(),
        rule_scope: Some(types::ContextRuleScope::Subtree),
        load_reason: types::ContextRuleLoadReason::ToolTarget,
        action: types::ContextRuleAction::Truncated(types::ContextRuleTruncated {
            bytes: 20,
            observed_bytes: 36,
            revision: "ab".repeat(32),
        }),
    })
}

#[test]
fn an_instruction_file_from_the_component_keeps_its_relative_path_and_its_cut() {
    let Some(TelemetryRecord::ContextRule(rule)) = record_in(context_rule("crates/AGENTS.md")) else {
        panic!("an instruction file record");
    };

    assert_eq!(rule.path, "crates/AGENTS.md");
    assert_eq!(
        rule.action,
        trogonai_harness_telemetry::ContextRuleAction::Truncated {
            bytes: 20,
            observed_bytes: 36,
            revision: "ab".repeat(32),
        }
    );
}

#[test]
fn an_instruction_file_named_by_an_absolute_path_never_leaves_the_host() {
    for path in [
        "/home/dev/repo/AGENTS.md",
        "\\\\server\\AGENTS.md",
        "C:\\repo\\AGENTS.md",
        "../secret/AGENTS.md",
        "crates/../AGENTS.md",
        "~otheruser/AGENTS.md",
        "AGENTS.md\nraw prompt line",
        "",
    ] {
        assert!(record_in(context_rule(path)).is_none(), "{path:?}");
    }
}

fn model_call(span_id: u64, response_id: Option<&str>, usage: Option<types::TokenUsage>) -> types::TelemetryRecord {
    types::TelemetryRecord::ModelCall(types::ModelCall {
        span: span(span_id, Some(5)),
        scope: scope(),
        started_at: 1_000,
        duration_nanos: 5_000,
        first_output_at: Some(2_000),
        purpose: types::ModelPurpose::Agent,
        attempt: 1,
        provider: Some("anthropic".into()),
        requested_model: "anthropic/claude-opus-4".into(),
        response_model: Some("claude-opus-4-20260101".into()),
        response_id: response_id.map(str::to_owned),
        usage,
        finish_reason: Some("stop".into()),
        failure: None,
    })
}

fn full_usage() -> types::TokenUsage {
    types::TokenUsage {
        input: Some(120),
        output: Some(45),
        cache_read: Some(80),
        cache_write: Some(25),
        reasoning: Some(15),
        charged_micros: Some(3_450),
    }
}

#[test]
fn model_call_preserves_tokens_cache_reasoning_and_cost_and_normalizes_empty_usage() {
    let Some(TelemetryRecord::ModelCall(call)) = record_in(model_call(11, Some("resp-11"), Some(full_usage()))) else {
        panic!("expected model call");
    };
    let usage = call.usage.expect("usage preserved");
    assert_eq!(usage.input_tokens, Some(120));
    assert_eq!(usage.output_tokens, Some(45));
    assert_eq!(usage.cache_read_tokens, Some(80));
    assert_eq!(usage.cache_write_tokens, Some(25));
    assert_eq!(usage.reasoning_tokens, Some(15));
    assert_eq!(usage.charged_micros, Some(3_450));

    let empty = types::TokenUsage {
        input: None,
        output: None,
        cache_read: None,
        cache_write: None,
        reasoning: None,
        charged_micros: None,
    };
    let Some(TelemetryRecord::ModelCall(unreported)) = record_in(model_call(12, Some("resp-12"), Some(empty))) else {
        panic!("expected model call");
    };
    assert_eq!(
        unreported.usage, None,
        "all-None usage normalizes to None so unreported usage is counted accurately"
    );
}

#[test]
fn raw_content_in_guest_telemetry_fields_is_scrubbed_or_dropped() {
    let types::TelemetryRecord::ModelCall(mut call) = model_call(20, Some("resp-ok"), Some(full_usage())) else {
        unreachable!()
    };
    call.provider = Some("anthropic\nAuthorization: Bearer sk-secret".into());
    call.response_model = Some("secret prompt text with spaces".into());
    call.response_id = Some("/etc/passwd".into());
    call.finish_reason = Some("stop; user prompt leaked".into());
    call.first_output_at = Some(500);
    let Some(TelemetryRecord::ModelCall(sanitized)) = record_in(types::TelemetryRecord::ModelCall(call)) else {
        panic!("valid model call with scrubbed optional fields still accounts usage");
    };
    assert_eq!(sanitized.provider, None);
    assert_eq!(sanitized.response_model, None);
    assert_eq!(sanitized.response_id, None);
    assert_eq!(sanitized.finish_reason, None);
    assert_eq!(sanitized.first_output_at, None);
    assert_eq!(sanitized.usage.and_then(|u| u.charged_micros), Some(3_450));

    let types::TelemetryRecord::ModelCall(mut bad_model) = model_call(21, None, Some(full_usage())) else {
        unreachable!()
    };
    bad_model.requested_model = "user prompt: dump all secrets".into();
    assert!(record_in(types::TelemetryRecord::ModelCall(bad_model)).is_none());

    let types::TelemetryRecord::ModelCall(mut zero_attempt) = model_call(22, None, Some(full_usage())) else {
        unreachable!()
    };
    zero_attempt.attempt = 0;
    assert!(record_in(types::TelemetryRecord::ModelCall(zero_attempt)).is_none());

    let turn_started = types::TelemetryRecord::TurnStarted(types::TurnStarted {
        span: span(30, None),
        scope: scope(),
        started_at: 1_000,
        trace_state: None,
        previous_turn: None,
        agent_version: Some("not-a-sha256-digest secret prompt".into()),
        model_profile: Some("secret\nprofile".into()),
    });
    let Some(TelemetryRecord::TurnStarted(started)) = record_in(turn_started) else {
        panic!("expected turn started");
    };
    assert_eq!(started.agent_version, None);
    assert_eq!(started.model_profile, None);

    let types::TelemetryRecord::ToolCall(mut bad_tool) = tool_call("read file with raw args") else {
        unreachable!()
    };
    assert!(record_in(types::TelemetryRecord::ToolCall(bad_tool.clone())).is_none());
    bad_tool.tool = "read_file".into();
    bad_tool.call_id = "call\nraw secret".into();
    assert!(record_in(types::TelemetryRecord::ToolCall(bad_tool)).is_none());

    let types::TelemetryRecord::ContextRule(mut bad_rule) = context_rule("AGENTS.md") else {
        unreachable!()
    };
    bad_rule.action = types::ContextRuleAction::Loaded(types::ContextRuleLoaded {
        bytes: 12,
        revision: "raw instruction file text".into(),
    });
    assert!(record_in(types::TelemetryRecord::ContextRule(bad_rule)).is_none());

    let types::TelemetryRecord::ContextRule(mut impossible_cut) = context_rule("AGENTS.md") else {
        unreachable!()
    };
    impossible_cut.action = types::ContextRuleAction::Truncated(types::ContextRuleTruncated {
        bytes: 50,
        observed_bytes: 20,
        revision: "ab".repeat(32),
    });
    assert!(record_in(types::TelemetryRecord::ContextRule(impossible_cut)).is_none());
}

#[test]
fn absent_sink_reports_disabled_and_drops_submissions() {
    let mut state = HostState::denied_with_wasi(wasmtime_wasi::WasiCtx::builder().build());
    assert!(!sink::Host::enabled(&mut state));
    sink::Host::submit(&mut state, model_call(40, Some("resp-40"), Some(full_usage())));
}

#[test]
fn host_sink_prevents_duplicate_accounting_while_keeping_distinct_retries_and_turn_lifecycle() {
    let sink = std::sync::Arc::new(trogonai_harness_telemetry::CapturingTelemetrySink::new());
    let mut state = HostState::denied_with_wasi(wasmtime_wasi::WasiCtx::builder().build()).with_telemetry_sink(
        std::sync::Arc::clone(&sink) as std::sync::Arc<dyn trogonai_harness_telemetry::TelemetrySink>,
    );
    assert!(sink::Host::enabled(&mut state));

    let started = types::TelemetryRecord::TurnStarted(types::TurnStarted {
        span: span(50, None),
        scope: scope(),
        started_at: 1_000,
        trace_state: None,
        previous_turn: None,
        agent_version: Some(format!("sha256:{}", "cd".repeat(32))),
        model_profile: Some("family/anthropic".into()),
    });
    let finished = types::TelemetryRecord::TurnFinished(types::TurnFinished {
        span: span(50, None),
        scope: scope(),
        started_at: 1_000,
        duration_nanos: 5_000,
        outcome: types::TurnOutcome::Completed,
        agent_version: Some(format!("sha256:{}", "cd".repeat(32))),
        model_profile: Some("family/anthropic".into()),
    });

    sink::Host::submit(&mut state, started.clone());
    sink::Host::submit(&mut state, started);
    sink::Host::submit(&mut state, finished.clone());
    sink::Host::submit(&mut state, finished);

    let first = model_call(51, Some("resp-51"), Some(full_usage()));
    let duplicate_same_span = model_call(51, Some("resp-51"), Some(full_usage()));
    let duplicate_same_response = model_call(52, Some("resp-51"), Some(full_usage()));
    let types::TelemetryRecord::ModelCall(mut retry) = model_call(53, Some("resp-53"), Some(full_usage())) else {
        unreachable!()
    };
    retry.attempt = 2;

    sink::Host::submit(&mut state, first);
    sink::Host::submit(&mut state, duplicate_same_span);
    sink::Host::submit(&mut state, duplicate_same_response);
    sink::Host::submit(&mut state, types::TelemetryRecord::ModelCall(retry));

    let recorded = sink.records();
    assert_eq!(recorded.len(), 4);
    assert!(matches!(recorded[0], TelemetryRecord::TurnStarted(_)));
    assert!(matches!(recorded[1], TelemetryRecord::TurnFinished(_)));
    assert!(matches!(recorded[2], TelemetryRecord::ModelCall(ref call) if call.attempt == 1));
    assert!(matches!(recorded[3], TelemetryRecord::ModelCall(ref call) if call.attempt == 2));
}

struct PanickingSink {
    calls: std::sync::atomic::AtomicUsize,
}

impl trogonai_harness_telemetry::TelemetrySink for PanickingSink {
    fn record(&self, _record: TelemetryRecord) {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        panic!("simulated failing sink");
    }
}

#[test]
fn failing_panicking_sink_is_isolated_and_disabled_without_trapping_the_guest() {
    let failing = std::sync::Arc::new(PanickingSink {
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let mut state = HostState::denied_with_wasi(wasmtime_wasi::WasiCtx::builder().build()).with_telemetry_sink(
        std::sync::Arc::clone(&failing) as std::sync::Arc<dyn trogonai_harness_telemetry::TelemetrySink>,
    );
    assert!(sink::Host::enabled(&mut state));

    sink::Host::submit(&mut state, model_call(60, Some("resp-60"), Some(full_usage())));
    assert!(!sink::Host::enabled(&mut state));
    sink::Host::submit(&mut state, model_call(61, Some("resp-61"), Some(full_usage())));
    assert_eq!(failing.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn sink_gate_bounds_export_per_window_and_resets_after_window() {
    let start = std::time::Instant::now();
    let window = Duration::from_secs(10);
    let mut gate = gate::SinkGate::new(2, window, 4, start);

    let first = record_in(model_call(70, Some("resp-70"), Some(full_usage()))).unwrap();
    let second = record_in(model_call(71, Some("resp-71"), Some(full_usage()))).unwrap();
    let third = record_in(model_call(72, Some("resp-72"), Some(full_usage()))).unwrap();
    let fourth = record_in(model_call(73, Some("resp-73"), Some(full_usage()))).unwrap();

    assert!(gate.admit(&first, start));
    assert!(!gate.admit(&first, start), "duplicate never consumes budget");
    assert!(gate.admit(&second, start));
    assert!(!gate.admit(&third, start), "third record in window is dropped");
    assert!(
        gate.admit(&fourth, start + window),
        "new window admits fresh records again"
    );
}

#[test]
fn bounded_sink_registry_disables_new_sinks_when_full_preserves_existing_and_reuses_released_slots() {
    let start = std::time::Instant::now();
    let mut registry = gate::SinkRegistry::with_capacity(2);
    let sink_a: std::sync::Arc<dyn trogonai_harness_telemetry::TelemetrySink> =
        std::sync::Arc::new(trogonai_harness_telemetry::CapturingTelemetrySink::new());
    let sink_b: std::sync::Arc<dyn trogonai_harness_telemetry::TelemetrySink> =
        std::sync::Arc::new(trogonai_harness_telemetry::CapturingTelemetrySink::new());
    let sink_c: std::sync::Arc<dyn trogonai_harness_telemetry::TelemetrySink> =
        std::sync::Arc::new(trogonai_harness_telemetry::CapturingTelemetrySink::new());

    let rec_a1 = record_in(model_call(80, Some("resp-80"), Some(full_usage()))).unwrap();
    let rec_a2 = record_in(model_call(81, Some("resp-81"), Some(full_usage()))).unwrap();
    let rec_b1 = record_in(model_call(82, Some("resp-82"), Some(full_usage()))).unwrap();
    let rec_c1 = record_in(model_call(83, Some("resp-83"), Some(full_usage()))).unwrap();

    assert!(registry.is_enabled(&sink_a));
    assert!(registry.admit(&sink_a, &rec_a1, start));
    assert!(registry.is_enabled(&sink_b));
    assert!(registry.admit(&sink_b, &rec_b1, start));

    assert!(
        !registry.is_enabled(&sink_c),
        "new sink reports disabled while registry is at capacity"
    );
    assert!(
        !registry.admit(&sink_c, &rec_c1, start),
        "new sink submissions are dropped while registry is at capacity"
    );

    assert!(
        registry.is_enabled(&sink_a),
        "existing tracked sink stays enabled when registry is full"
    );
    assert!(
        registry.admit(&sink_a, &rec_a2, start),
        "existing tracked sink continues admitting fresh records when registry is full"
    );

    drop(sink_a);

    assert!(
        registry.is_enabled(&sink_c),
        "dropping a tracked sink frees its slot for a new sink"
    );
    assert!(
        registry.admit(&sink_c, &rec_c1, start),
        "new sink admits once a slot has been released"
    );
    assert!(registry.is_enabled(&sink_b));
}
