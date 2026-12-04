use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::any_value;
use prost::Message;

use super::*;
use crate::model::{ModelPurpose, Scope, SpanContext, SpanPosition};

fn rule(action: &'static str) -> ContextRule {
    ContextRule {
        within: SpanContext {
            trace_id: [7; 16],
            span_id: [1; 8],
            flags: 0x01,
        },
        scope: Scope {
            session: Some("session-1".to_owned()),
            turn: Some(2),
            step: Some(3),
            subagent: None,
        },
        at: 1_000,
        path: "crates/parser/AGENTS.md".to_owned(),
        rule_scope: Some(names::TROGONAI_CONTEXT_RULE_SCOPE_SUBTREE),
        load_reason: names::TROGONAI_CONTEXT_RULE_LOAD_REASON_TOOL_TARGET,
        action,
        omission_reason: None,
        bytes: Some(412),
        observed_bytes: None,
        revision: Some("ab".repeat(32)),
    }
}

#[test]
fn an_event_is_a_log_record_named_for_it_under_the_span_it_belongs_to() {
    let body = request(
        &[Attribute::str("service.name", "agent")],
        &[context_rule(&rule("loaded"))],
    );

    let decoded = ExportLogsServiceRequest::decode(body.as_slice()).unwrap();
    let scope_logs = &decoded.resource_logs[0].scope_logs[0];
    assert_eq!(scope_logs.scope.as_ref().unwrap().name, names::SCOPE_NAME);
    assert_eq!(scope_logs.schema_url, names::SCHEMA_URL);
    let record = &scope_logs.log_records[0];
    assert_eq!(record.event_name, "trogonai.context.rule");
    assert_eq!(record.trace_id, vec![7; 16]);
    assert_eq!(record.span_id, vec![1; 8]);
    assert_eq!(record.flags, 0x01);
    assert_eq!(record.time_unix_nano, 1_000);
    assert_eq!(record.severity_number, 9);
    // The line names the file and what became of it; the file's text never
    // leaves.
    assert_eq!(
        record.body.as_ref().and_then(|body| body.value.clone()),
        Some(any_value::Value::StringValue(
            "loaded crates/parser/AGENTS.md".to_owned()
        ))
    );
    let value = |key: &str| {
        record
            .attributes
            .iter()
            .find(|pair| pair.key == key)
            .and_then(|pair| pair.value.as_ref())
            .and_then(|value| value.value.clone())
    };
    assert_eq!(
        value("trogonai.context.rule.path"),
        Some(any_value::Value::StringValue("crates/parser/AGENTS.md".to_owned()))
    );
    assert_eq!(
        value("trogonai.context.rule.scope"),
        Some(any_value::Value::StringValue("subtree".to_owned()))
    );
    assert_eq!(
        value("trogonai.context.rule.load_reason"),
        Some(any_value::Value::StringValue("tool_target".to_owned()))
    );
    assert_eq!(
        value("trogonai.context.rule.bytes"),
        Some(any_value::Value::IntValue(412))
    );
    assert_eq!(value("trogonai.step"), Some(any_value::Value::IntValue(3)));
    assert_eq!(value("trogonai.context.rule.omission_reason"), None);
}

#[test]
fn an_omitted_file_carries_its_reason_and_no_size() {
    let omitted = ContextRule {
        action: names::TROGONAI_CONTEXT_RULE_ACTION_OMITTED,
        omission_reason: Some(names::TROGONAI_CONTEXT_RULE_OMISSION_REASON_SYMLINK),
        rule_scope: None,
        bytes: None,
        revision: None,
        ..rule("omitted")
    };

    let event = context_rule(&omitted);

    let keys: Vec<&str> = event
        .attributes
        .iter()
        .map(|attribute| attribute.key.as_str())
        .collect();
    assert!(keys.contains(&"trogonai.context.rule.omission_reason"));
    assert!(!keys.contains(&"trogonai.context.rule.bytes"));
    assert!(!keys.contains(&"trogonai.context.rule.revision"));
    assert!(!keys.contains(&"trogonai.context.rule.scope"));
}

#[test]
fn events_written_at_the_same_moment_keep_lines_a_log_backend_tells_apart() {
    let mut omitted = rule("omitted");
    omitted.path = "crates/vendor/AGENTS.md".to_owned();
    omitted.omission_reason = Some(names::TROGONAI_CONTEXT_RULE_OMISSION_REASON_SYMLINK);
    omitted.bytes = None;
    let mut truncated = rule("truncated");
    truncated.path = "AGENTS.md".to_owned();

    let events = [
        context_rule(&rule("loaded")),
        context_rule(&truncated),
        context_rule(&omitted),
    ];

    // Loki keeps one record per stream, timestamp and line.
    assert!(events.iter().all(|event| event.at == 1_000));
    assert_eq!(
        events.iter().map(|event| event.body.as_str()).collect::<Vec<_>>(),
        [
            "loaded crates/parser/AGENTS.md",
            "truncated AGENTS.md",
            "omitted crates/vendor/AGENTS.md (symlink)"
        ]
    );
}

#[test]
fn files_named_alike_at_the_same_moment_are_numbered_apart() {
    let mut outside = rule("loaded");
    outside.path = "AGENTS.md".to_owned();
    let mut later = outside.clone();
    later.at = 2_000;
    let mut events = vec![
        context_rule(&outside),
        context_rule(&outside),
        context_rule(&rule("loaded")),
        context_rule(&outside),
        context_rule(&later),
    ];

    distinguish(&mut events);

    assert_eq!(
        events.iter().map(|event| event.body.as_str()).collect::<Vec<_>>(),
        [
            "loaded AGENTS.md",
            "loaded AGENTS.md #2",
            "loaded crates/parser/AGENTS.md",
            "loaded AGENTS.md #3",
            "loaded AGENTS.md"
        ]
    );
}

#[test]
fn first_output_is_a_log_record_under_its_request() {
    let call = ModelCall {
        span: SpanPosition {
            context: SpanContext {
                trace_id: [7; 16],
                span_id: [4; 8],
                flags: 0x01,
            },
            parent: Some([1; 8]),
        },
        scope: Scope {
            session: Some("session-1".to_owned()),
            turn: Some(2),
            step: None,
            subagent: None,
        },
        started_at: 1_000,
        duration: 500,
        first_output_at: Some(1_100),
        purpose: ModelPurpose::Agent,
        attempt: 1,
        provider: None,
        requested_model: "a-model".to_owned(),
        response_model: None,
        response_id: None,
        usage: None,
        finish_reason: None,
        failure: None,
    };

    let event = first_output(&call).expect("the request had output");

    assert_eq!(event.name, "trogonai.first_output");
    assert_eq!(event.span_id, call.span.context.span_id);
    assert_eq!(event.trace_id, call.span.context.trace_id);
    assert_eq!(Some(event.at), call.first_output_at);
    assert_eq!(event.body, "first output from a-model (attempt 1)");
    assert!(
        first_output(&ModelCall {
            first_output_at: None,
            ..call
        })
        .is_none()
    );
}
