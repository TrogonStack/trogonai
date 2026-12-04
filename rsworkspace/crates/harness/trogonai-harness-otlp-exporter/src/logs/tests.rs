use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::any_value;
use prost::Message;

use super::*;
use crate::model::{Scope, SpanContext};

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
    assert!(record.body.is_none(), "the file's text never leaves");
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
