use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::time::SystemTime;

use trogonai_harness_telemetry::{
    ContextRuleRecord, ModelCallRecord, SpanId, TraceFlags, TraceId, TurnFinishedRecord, TurnStartedRecord,
};
use trogonai_harness_types::{ProviderUsage, SessionId};

use super::*;

fn span(span_id: u64) -> SpanPosition {
    SpanPosition {
        context: SpanContext {
            trace_id: TraceId::from_bytes([1; 16]).expect("non-zero trace"),
            span_id: SpanId::from_bytes(span_id.to_be_bytes()).expect("non-zero span"),
            flags: TraceFlags::LOCAL_ROOT,
        },
        parent: None,
    }
}

fn scope() -> TelemetryScope {
    TelemetryScope {
        session: Some(SessionId::new("session-1").expect("valid session")),
        turn: NonZeroU64::new(1),
        step: NonZeroU64::new(1),
        subagent: None,
    }
}

fn model_record(span_id: u64, response_id: Option<&str>, usage: Option<ProviderUsage>) -> TelemetryRecord {
    TelemetryRecord::ModelCall(Box::new(ModelCallRecord {
        span: span(span_id),
        scope: scope(),
        started_at: SystemTime::UNIX_EPOCH + Duration::from_secs(10),
        duration: Duration::from_millis(250),
        first_output_at: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(10) + Duration::from_millis(50)),
        purpose: ModelPurpose::Agent,
        attempt: 1,
        provider: Some("anthropic".to_owned()),
        requested_model: "anthropic/claude-opus-4".to_owned(),
        response_model: Some("claude-opus-4".to_owned()),
        response_id: response_id.map(str::to_owned),
        usage,
        finish_reason: Some("stop".to_owned()),
        failure: None,
    }))
}

#[test]
fn disabled_host_sink_returns_none_and_emits_nothing() {
    let called = Arc::new(AtomicUsize::new(0));
    let sink_called = Arc::clone(&called);
    let sink = host_sink_with(
        || false,
        move |_| {
            sink_called.fetch_add(1, Ordering::SeqCst);
        },
        || 0,
        16,
        1_000,
        16,
    );
    assert!(sink.is_none());
    assert_eq!(called.load(Ordering::SeqCst), 0);
}

#[test]
fn model_usage_preserves_tokens_cache_reasoning_cost_and_normalizes_empty_usage() {
    let usage = ProviderUsage {
        input_tokens: Some(100),
        output_tokens: Some(40),
        cache_read_tokens: Some(60),
        cache_write_tokens: Some(20),
        reasoning_tokens: Some(12),
        charged_micros: Some(2_500),
    };
    let (types::TelemetryRecord::ModelCall(wire), _, _) =
        record_out_checked(&model_record(1, Some("resp-1"), Some(usage))).expect("valid record")
    else {
        panic!("expected model call");
    };
    let wire_usage = wire.usage.expect("usage mapped");
    assert_eq!(wire_usage.input, Some(100));
    assert_eq!(wire_usage.output, Some(40));
    assert_eq!(wire_usage.cache_read, Some(60));
    assert_eq!(wire_usage.cache_write, Some(20));
    assert_eq!(wire_usage.reasoning, Some(12));
    assert_eq!(wire_usage.charged_micros, Some(2_500));

    let (types::TelemetryRecord::ModelCall(empty_wire), _, _) =
        record_out_checked(&model_record(2, Some("resp-2"), Some(ProviderUsage::default()))).expect("valid record")
    else {
        panic!("expected model call");
    };
    assert!(
        empty_wire.usage.is_none(),
        "all-None ProviderUsage maps to None so unreported usage is counted"
    );
}

#[test]
fn guest_sink_prevents_duplicate_accounting_and_bounds_export_per_window() {
    let sent = Arc::new(Mutex::new(Vec::<types::TelemetryRecord>::new()));
    let sink_sent = Arc::clone(&sent);
    let now = Arc::new(AtomicU64::new(1_000));
    let sink_now = Arc::clone(&now);
    let sink = host_sink_with(
        || true,
        move |record| {
            sink_sent.lock().expect("sent").push(record.clone());
        },
        move || sink_now.load(Ordering::SeqCst),
        2,
        10_000,
        16,
    )
    .expect("enabled sink");

    let usage = Some(ProviderUsage {
        input_tokens: Some(10),
        output_tokens: Some(5),
        charged_micros: Some(50),
        ..ProviderUsage::default()
    });
    let mut retry = model_record(12, Some("resp-12"), usage);
    if let TelemetryRecord::ModelCall(ref mut call) = retry {
        call.attempt = 2;
    }
    sink.record(model_record(10, Some("resp-10"), usage));
    sink.record(model_record(10, Some("resp-10"), usage));
    sink.record(model_record(11, Some("resp-10"), usage));
    sink.record(retry);
    sink.record(model_record(13, Some("resp-13"), usage));
    assert_eq!(sent.lock().expect("sent").len(), 2);

    now.store(11_000, Ordering::SeqCst);
    sink.record(model_record(14, Some("resp-14"), usage));
    assert_eq!(sent.lock().expect("sent").len(), 3);
}

#[test]
fn turn_started_and_finished_share_span_without_false_deduplication() {
    let sent = Arc::new(Mutex::new(Vec::<types::TelemetryRecord>::new()));
    let sink_sent = Arc::clone(&sent);
    let sink = host_sink_with(
        || true,
        move |record| {
            sink_sent.lock().expect("sent").push(record.clone());
        },
        || 1_000,
        8,
        10_000,
        16,
    )
    .expect("enabled sink");

    let started = TelemetryRecord::TurnStarted(TurnStartedRecord {
        span: span(20),
        scope: scope(),
        started_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1),
        trace_state: None,
        previous_turn: None,
        agent_version: Some(format!("sha256:{}", "ab".repeat(32))),
        model_profile: Some("family/anthropic".to_owned()),
    });
    let finished = TelemetryRecord::TurnFinished(TurnFinishedRecord {
        span: span(20),
        scope: scope(),
        started_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1),
        duration: Duration::from_secs(2),
        outcome: TurnOutcome::Completed,
        agent_version: Some(format!("sha256:{}", "ab".repeat(32))),
        model_profile: Some("family/anthropic".to_owned()),
    });
    sink.record(started.clone());
    sink.record(started);
    sink.record(finished.clone());
    sink.record(finished);
    assert_eq!(sent.lock().expect("sent").len(), 2);
}

#[test]
fn raw_content_is_stripped_or_dropped_before_crossing_wit() {
    let mut record = model_record(30, Some("raw prompt text"), None);
    if let TelemetryRecord::ModelCall(ref mut call) = record {
        call.provider = Some("anthropic\nBearer secret".to_owned());
        call.finish_reason = Some("stop with raw content".to_owned());
    }
    let (types::TelemetryRecord::ModelCall(wire), _, _) = record_out_checked(&record).expect("sanitized model call")
    else {
        panic!("expected model call");
    };
    assert_eq!(wire.provider, None);
    assert_eq!(wire.response_id, None);
    assert_eq!(wire.finish_reason, None);

    let bad_rule = TelemetryRecord::ContextRule(ContextRuleRecord {
        within: span(31).context,
        scope: scope(),
        at: SystemTime::UNIX_EPOCH + Duration::from_secs(1),
        path: "/fixture/secret/AGENTS.md".to_owned(),
        rule_scope: Some(ContextRuleScope::Workspace),
        load_reason: ContextRuleLoadReason::TurnStart,
        action: ContextRuleAction::Loaded {
            bytes: 10,
            revision: "ab".repeat(32),
        },
    });
    assert!(record_out_checked(&bad_rule).is_none());

    let bad_revision = TelemetryRecord::ContextRule(ContextRuleRecord {
        within: span(32).context,
        scope: scope(),
        at: SystemTime::UNIX_EPOCH + Duration::from_secs(1),
        path: "AGENTS.md".to_owned(),
        rule_scope: Some(ContextRuleScope::Workspace),
        load_reason: ContextRuleLoadReason::TurnStart,
        action: ContextRuleAction::Loaded {
            bytes: 10,
            revision: "raw file contents".to_owned(),
        },
    });
    assert!(record_out_checked(&bad_revision).is_none());
}

#[test]
fn failing_submit_trips_guest_sink_without_panicking() {
    let calls = Arc::new(AtomicUsize::new(0));
    let sink_calls = Arc::clone(&calls);
    let sink = host_sink_with(
        || true,
        move |_| {
            sink_calls.fetch_add(1, Ordering::SeqCst);
            panic!("host submit failed");
        },
        || 1_000,
        8,
        10_000,
        16,
    )
    .expect("enabled sink");

    sink.record(model_record(40, None, None));
    sink.record(model_record(41, None, None));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
