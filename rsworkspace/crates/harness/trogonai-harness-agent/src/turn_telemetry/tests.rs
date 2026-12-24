use std::sync::atomic::{AtomicU8, Ordering};

use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_telemetry::CapturingTelemetrySink;
use trogonai_harness_types::{ModelId, ToolCallId, ToolName, ToolUsage};

use super::*;
use trogonai_harness_types::web::{ToolNetworkCall, ToolNetworkCallKind};

struct Counting(AtomicU8);

impl Entropy for Counting {
    fn fill(&self, bytes: &mut [u8]) {
        for byte in bytes {
            *byte = self.0.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        }
    }
}

fn turn() -> (TurnTelemetry, Arc<CapturingTelemetrySink>) {
    let sink = Arc::new(CapturingTelemetrySink::new());
    let session = SessionTelemetry::new(
        sink.clone(),
        Arc::new(Counting(AtomicU8::new(0))),
        Arc::new(FixedClock::new()),
    );
    (session.turn(NonZeroU64::MIN, None), sink)
}

fn profile() -> ModelProfile {
    ModelProfile::for_model(&ModelId::new("a-model").unwrap())
}

fn call(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).unwrap(),
        ToolName::new("mcp__docs__search").unwrap(),
        "{}".into(),
    )
}

#[test]
fn a_turn_reports_its_opening_and_its_ending_once_each() {
    let (turn, sink) = turn();

    turn.started(None, &profile());
    turn.started(None, &profile());
    turn.finished(PromptOutcome::Interrupted);
    turn.finished(PromptOutcome::Error);

    let records = sink.records();
    assert_eq!(records.len(), 2);
    let TelemetryRecord::TurnFinished(finished) = &records[1] else {
        unreachable!("the second record closes the turn");
    };
    assert_eq!(finished.outcome, TurnOutcome::Interrupted);
}

#[test]
fn the_definition_a_turn_opened_under_is_reported_at_both_ends() {
    let (turn, sink) = turn();
    let definition = ContentHash::of(b"definition");

    turn.started(Some(definition), &profile());
    turn.finished(PromptOutcome::Assistant);

    let version = Some(format!("sha256:{definition}"));
    let records = sink.records();
    let [
        TelemetryRecord::TurnStarted(started),
        TelemetryRecord::TurnFinished(finished),
    ] = &records[..]
    else {
        unreachable!("an opening and an ending");
    };
    assert_eq!(started.agent_version, version);
    assert_eq!(finished.agent_version, version);
}

#[test]
fn the_model_profile_a_turn_opened_under_is_reported_at_both_ends() {
    let (turn, sink) = turn();
    let glm = ModelProfile::for_model(&ModelId::new("zai/glm-5.2").unwrap());

    turn.started(None, &glm);
    turn.finished(PromptOutcome::Assistant);

    let profile = Some("model/zai/glm-5.2".to_owned());
    let records = sink.records();
    let [
        TelemetryRecord::TurnStarted(started),
        TelemetryRecord::TurnFinished(finished),
    ] = &records[..]
    else {
        unreachable!("an opening and an ending");
    };
    assert_eq!(started.model_profile, profile);
    assert_eq!(finished.model_profile, profile);
}

#[test]
fn a_call_refused_twice_on_its_way_out_is_reported_once() {
    let (turn, sink) = turn();
    let refused = call("refused");

    record_refused_call(Some(&turn), &refused, TraceContext::new());
    record_refused_call(Some(&turn), &refused, TraceContext::new());

    let records = sink.records();
    assert_eq!(records.len(), 1);
    let TelemetryRecord::ToolCall(record) = &records[0] else {
        unreachable!("the only record is the refused call");
    };
    assert_eq!(record.outcome, ToolOutcome::Rejected);
    assert_eq!(record.duration, Duration::ZERO);
    assert_eq!(record.span.parent, Some(turn.span().span_id));
}

#[test]
fn a_tool_served_by_an_mcp_server_is_reported_as_one() {
    let (turn, sink) = turn();
    let mcp = call("searched");

    turn.tool_started(&mcp);
    turn.tool_finished(&mcp, ToolOutcome::Succeeded, None, TraceContext::new());

    let TelemetryRecord::ToolCall(record) = &sink.records()[0] else {
        unreachable!("the only record is the call");
    };
    assert_eq!(record.kind, ToolKind::Mcp);
}

#[test]
fn every_prompt_outcome_that_is_not_a_failure_is_named() {
    assert_eq!(turn_outcome(PromptOutcome::Assistant), TurnOutcome::Completed);
    assert_eq!(turn_outcome(PromptOutcome::Background), TurnOutcome::Completed);
    assert_eq!(turn_outcome(PromptOutcome::SteeringHandoff), TurnOutcome::Completed);
    assert_eq!(turn_outcome(PromptOutcome::Cancelled), TurnOutcome::Interrupted);
    assert_eq!(turn_outcome(PromptOutcome::RecoveryPaused), TurnOutcome::Paused);
    assert_eq!(turn_outcome(PromptOutcome::StepLimit), TurnOutcome::Failed);
}

#[test]
fn a_request_outside_any_turn_is_the_root_of_a_trace_of_its_own() {
    let sink = Arc::new(CapturingTelemetrySink::new());
    let session = SessionTelemetry::new(
        sink.clone(),
        Arc::new(Counting(AtomicU8::new(0))),
        Arc::new(FixedClock::new()),
    );
    let detached = session.detached();
    let call = || FinishedModelCall {
        context: TraceContext::new(),
        purpose: ModelPurpose::Compaction,
        attempt: std::num::NonZeroU32::MIN,
        provider: None,
        model: "a-model",
        started_at: SystemTime::UNIX_EPOCH,
        duration: Duration::ZERO,
        first_output_at: None,
        response_id: None,
        usage: None,
        finish_reason: None,
        failure: None,
    };

    detached.started(None, &profile());
    detached.model_call(call());
    detached.model_call(call());
    detached.finished(PromptOutcome::Assistant);

    let records = sink.records();
    assert_eq!(records.len(), 2, "no turn opened or closed: {records:?}");
    let spans: Vec<_> = records.iter().filter_map(TelemetryRecord::span).collect();
    assert!(spans.iter().all(|span| span.parent.is_none()));
    assert_ne!(spans[0].context.trace_id, spans[1].context.trace_id);
    let later = session.turn(NonZeroU64::MIN, None);
    later.started(None, &profile());
    let TelemetryRecord::TurnStarted(started) = &sink.records()[2] else {
        unreachable!("the turn opened");
    };
    assert_eq!(started.previous_turn, None, "a detached request is no previous turn");
}

#[test]
fn the_span_a_tool_call_hands_on_is_the_span_its_record_carries() {
    let (turn, sink) = turn();
    let traced = call("traced");

    let handed_on = turn.tool_started(&traced);
    assert_eq!(turn.tool_span(&traced.id), Some(handed_on));
    turn.tool_finished(&traced, ToolOutcome::Succeeded, None, TraceContext::new());

    let TelemetryRecord::ToolCall(record) = &sink.records()[0] else {
        unreachable!("the only record is the call");
    };
    assert_eq!(record.span.context, handed_on);
    assert_eq!(handed_on.trace_id, turn.span().trace_id);
    assert_eq!(turn.tool_span(&traced.id), None, "a finished call has no open span");
}

#[test]
fn a_childs_turn_continues_the_parents_trace_under_the_spawning_call() {
    let (parent_turn, _) = turn();
    let spawning = parent_turn.tool_started(&call("spawn"));
    let sink = Arc::new(CapturingTelemetrySink::new());
    let child = ChildTelemetry {
        session: Arc::new(SessionTelemetry::new(
            sink.clone(),
            Arc::new(Counting(AtomicU8::new(100))),
            Arc::new(FixedClock::new()),
        )),
        parent: spawning,
    };

    let child_turn = child.turn(NonZeroU64::new(3).unwrap());
    child_turn.started(None, &profile());

    let TelemetryRecord::TurnStarted(started) = &sink.records()[0] else {
        unreachable!("the child turn opened");
    };
    assert_eq!(started.span.context.trace_id, spawning.trace_id);
    assert_eq!(started.span.parent, Some(spawning.span_id));
    assert_eq!(started.scope.subagent, NonZeroU64::new(3));
}

#[test]
fn a_request_is_reported_as_the_attempt_its_step_numbered_it() {
    let (turn, sink) = turn();
    let request = |purpose, attempt| FinishedModelCall {
        context: TraceContext::new(),
        purpose,
        attempt: NonZeroU32::new(attempt).unwrap(),
        provider: None,
        model: "a-model",
        started_at: SystemTime::UNIX_EPOCH,
        duration: Duration::ZERO,
        first_output_at: None,
        response_id: None,
        usage: None,
        finish_reason: None,
        failure: None,
    };

    // A compaction request in the same step is a call of its own, not a retry
    // of the agent's, so both are first attempts.
    turn.model_call(request(ModelPurpose::Agent, 1));
    turn.model_call(request(ModelPurpose::Compaction, 1));
    turn.model_call(request(ModelPurpose::Agent, 2));

    let attempts: Vec<u32> = sink
        .records()
        .iter()
        .filter_map(|record| match record {
            TelemetryRecord::ModelCall(call) => Some(call.attempt),
            _ => None,
        })
        .collect();
    assert_eq!(attempts, [1, 1, 2]);
}

#[test]
fn a_request_a_tool_sent_hangs_under_its_call_even_after_the_call_ended() {
    let (turn, sink) = turn();
    let fetch = call("fetch");
    let tool_span = turn.tool_started(&fetch);
    turn.tool_finished(&fetch, ToolOutcome::Succeeded, None, TraceContext::new());
    let mut sent = ToolNetworkCall::new(
        ToolNetworkCallKind::WebFetch,
        SystemTime::UNIX_EPOCH,
        Duration::from_millis(40),
    );
    sent.status = Some(503);
    sent.failure = Some("Upstream(status 503: unavailable)".to_owned());

    turn.network_call(&fetch.id, &sent, TraceContext::new());

    let records = sink.records();
    let Some(TelemetryRecord::NetworkCall(request)) = records.last() else {
        unreachable!("the request was reported: {records:?}");
    };
    assert_eq!(request.span.parent, Some(tool_span.span_id));
    assert_eq!(request.span.context.trace_id, tool_span.trace_id);
    assert_eq!(request.kind, trogonai_harness_telemetry::NetworkCallKind::WebFetch);
    assert_eq!(request.status, Some(503));
    assert_eq!(request.failure.as_deref(), Some("Upstream"));
}

fn report(path: &str) -> ContextRuleReport {
    ContextRuleReport {
        source: format!("/home/dev/repo/{path}"),
        path: path.to_owned(),
        scope: Some(trogonai_harness_telemetry::ContextRuleScope::Subtree),
        action: trogonai_harness_telemetry::ContextRuleAction::Loaded {
            bytes: 12,
            revision: "ab".repeat(32),
        },
    }
}

#[test]
fn each_instruction_file_is_an_event_within_the_turns_span_at_its_step() {
    let (turn, sink) = turn();

    turn.context_rules(
        &[report("AGENTS.md"), report("crates/AGENTS.md")],
        ContextRuleLoadReason::ToolTarget,
        TraceContext::new().with_step(NonZeroU64::new(3).unwrap()),
    );

    let records = sink.records();
    assert_eq!(records.len(), 2);
    for record in &records {
        let TelemetryRecord::ContextRule(rule) = record else {
            unreachable!("only instruction files were reported");
        };
        assert_eq!(rule.within, turn.span());
        assert_eq!(rule.load_reason, ContextRuleLoadReason::ToolTarget);
        assert_eq!(rule.scope.step.map(NonZeroU64::get), Some(3));
        assert!(record.span().is_none(), "an event is not a span");
    }
}

#[test]
fn a_request_outside_any_turn_reports_no_instruction_files() {
    let sink = Arc::new(CapturingTelemetrySink::new());
    let session = SessionTelemetry::new(
        sink.clone(),
        Arc::new(Counting(AtomicU8::new(0))),
        Arc::new(FixedClock::new()),
    );

    session.detached().context_rules(
        &[report("AGENTS.md")],
        ContextRuleLoadReason::TurnStart,
        TraceContext::new(),
    );

    assert!(sink.records().is_empty());
}

#[test]
fn a_file_left_out_is_reported_once_a_turn_however_many_steps_find_it() {
    let (turn, sink) = turn();
    let omitted = ContextRuleReport {
        source: "/home/dev/repo/crates/AGENTS.md".to_owned(),
        path: "crates/AGENTS.md".to_owned(),
        scope: None,
        action: trogonai_harness_telemetry::ContextRuleAction::Omitted(
            trogonai_harness_telemetry::ContextRuleOmission::Oversized,
        ),
    };

    for _ in 0..3 {
        turn.context_rules(
            &[omitted.clone(), report("AGENTS.md")],
            ContextRuleLoadReason::ToolTarget,
            TraceContext::new(),
        );
    }

    let records = sink.records();
    assert_eq!(records.len(), 4, "one omission and three loads: {records:?}");

    let capped = ContextRuleReport {
        action: trogonai_harness_telemetry::ContextRuleAction::Omitted(
            trogonai_harness_telemetry::ContextRuleOmission::TotalLimit,
        ),
        ..omitted
    };
    turn.context_rules(&[capped], ContextRuleLoadReason::ToolTarget, TraceContext::new());
    assert_eq!(sink.records().len(), 5, "a new reason for the same file is reported");
}

#[test]
fn a_search_a_model_answered_is_also_reported_as_a_web_search_model_call() {
    let (turn, sink) = turn();
    let search = call("web_search");
    let tool_span = turn.tool_started(&search);
    let mut sent = ToolNetworkCall::new(
        ToolNetworkCallKind::WebSearch,
        SystemTime::UNIX_EPOCH,
        Duration::from_millis(900),
    );
    sent.status = Some(200);
    sent.model = Some("search-worker".to_owned());
    sent.usage = Some(ToolUsage {
        input_tokens: 40,
        output_tokens: 12,
        web_search_requests: 1,
    });
    sent.stop_reason = Some("end_turn".to_owned());

    turn.network_call(&search.id, &sent, TraceContext::new());

    let records = sink.records();
    let [TelemetryRecord::ModelCall(model), TelemetryRecord::NetworkCall(request)] = records.as_slice() else {
        unreachable!("a model call and a network call were reported: {records:?}");
    };
    assert_eq!(model.purpose, SpanPurpose::WebSearch);
    assert_eq!(model.requested_model, "search-worker");
    assert_eq!(model.span.parent, Some(tool_span.span_id));
    assert_ne!(model.span.context.span_id, request.span.context.span_id);
    assert_eq!(model.finish_reason.as_deref(), Some("end_turn"));
    let usage = model.usage.expect("the worker's usage is reported");
    assert_eq!((usage.input_tokens, usage.output_tokens), (Some(40), Some(12)));
}

#[test]
fn a_request_no_model_answered_is_only_a_network_call() {
    let (turn, sink) = turn();
    let fetch = call("fetch");
    turn.tool_started(&fetch);
    let sent = ToolNetworkCall::new(
        ToolNetworkCallKind::WebFetch,
        SystemTime::UNIX_EPOCH,
        Duration::from_millis(40),
    );

    turn.network_call(&fetch.id, &sent, TraceContext::new());

    let records = sink.records();
    assert!(
        matches!(records.as_slice(), [TelemetryRecord::NetworkCall(_)]),
        "{records:?}"
    );
}
