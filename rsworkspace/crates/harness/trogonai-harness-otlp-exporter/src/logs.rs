//! Events, written as log records under the span they belong to.
//!
//! OpenTelemetry is retiring the span-event API in favour of log records that
//! carry an `event_name` and the trace context of the span they happened in
//! (OTEP 4430). A record written this way still shows up beside its span in a
//! backend that joins the two, and the event's attributes are queryable the
//! way span-event attributes often are not.

use crate::conventions as names;
use crate::model::ContextRule;
use crate::otlp::{self, Attribute};
use crate::proto::Writer;
use crate::spans::scope_attributes;

/// `SeverityNumber.SEVERITY_NUMBER_INFO`.
const SEVERITY_INFO: u64 = 9;

/// One log record: an event.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// When, in Unix nanoseconds.
    pub at: u64,
    /// The registry's event name.
    pub name: &'static str,
    /// The trace it belongs to.
    pub trace_id: [u8; 16],
    /// The span it belongs to.
    pub span_id: [u8; 8],
    /// The W3C trace flags of that span.
    pub flags: u8,
    /// Its attributes.
    pub attributes: Vec<Attribute>,
}

/// The `trogonai.context.rule` event for one instruction file.
#[must_use]
pub fn context_rule(rule: &ContextRule) -> Event {
    let mut attributes = vec![
        Attribute::str(names::TROGONAI_CONTEXT_RULE_PATH, rule.path.clone()),
        Attribute::str(names::TROGONAI_CONTEXT_RULE_LOAD_REASON, rule.load_reason),
        Attribute::str(names::TROGONAI_CONTEXT_RULE_ACTION, rule.action),
    ];
    if let Some(scope) = rule.rule_scope {
        attributes.push(Attribute::str(names::TROGONAI_CONTEXT_RULE_SCOPE, scope));
    }
    if let Some(reason) = rule.omission_reason {
        attributes.push(Attribute::str(names::TROGONAI_CONTEXT_RULE_OMISSION_REASON, reason));
    }
    if let Some(bytes) = rule.bytes {
        attributes.push(Attribute::int(names::TROGONAI_CONTEXT_RULE_BYTES, bytes));
    }
    if let Some(bytes) = rule.observed_bytes {
        attributes.push(Attribute::int(names::TROGONAI_CONTEXT_RULE_OBSERVED_BYTES, bytes));
    }
    if let Some(revision) = &rule.revision {
        attributes.push(Attribute::str(names::TROGONAI_CONTEXT_RULE_REVISION, revision.clone()));
    }
    scope_attributes(&rule.scope, &mut attributes);
    Event {
        at: rule.at,
        name: names::EVENT_TROGONAI_CONTEXT_RULE,
        trace_id: rule.within.trace_id,
        span_id: rule.within.span_id,
        flags: rule.within.flags,
        attributes,
    }
}

/// `LogRecord`: time 1, severity_number 2, attributes 6, flags 8, trace_id 9,
/// span_id 10, observed_time 11, event_name 12.
fn log_record(event: &Event) -> Writer {
    let mut message = Writer::new();
    message.fixed64(1, event.at);
    message.varint(2, SEVERITY_INFO);
    otlp::attributes(&mut message, 6, &event.attributes);
    message.fixed32(8, u32::from(event.flags));
    message.bytes(9, &event.trace_id);
    message.bytes(10, &event.span_id);
    message.fixed64(11, event.at);
    message.string(12, event.name);
    message
}

/// `ExportLogsServiceRequest` holding `events` under one resource and scope.
///
/// `ExportLogsServiceRequest`: resource_logs 1. `ResourceLogs`: resource 1,
/// scope_logs 2. `ScopeLogs`: scope 1, log_records 2, schema_url 3.
#[must_use]
pub fn request(resource_attributes: &[Attribute], events: &[Event]) -> Vec<u8> {
    let mut scope_logs = Writer::new();
    scope_logs.message(1, otlp::scope());
    for one in events {
        scope_logs.message(2, log_record(one));
    }
    scope_logs.string(3, otlp::schema_url());
    let mut resource_logs = Writer::new();
    resource_logs.message(1, otlp::resource(resource_attributes));
    resource_logs.message(2, scope_logs);
    let mut request = Writer::new();
    request.message(1, resource_logs);
    request.finish()
}

#[cfg(test)]
mod tests;
