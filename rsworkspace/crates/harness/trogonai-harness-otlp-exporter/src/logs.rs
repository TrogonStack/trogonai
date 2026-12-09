//! Events, written as log records under the span they belong to.
//!
//! OpenTelemetry is retiring the span-event API in favour of log records that
//! carry an `event_name` and the trace context of the span they happened in
//! (OTEP 4430). A record written this way still shows up beside its span in a
//! backend that joins the two, and the event's attributes are queryable the
//! way span-event attributes often are not.

use crate::constants::SEVERITY_INFO;
use crate::conventions as names;
use crate::model::{ContextRule, ModelCall};
use crate::otlp::{self, Attribute};
use crate::proto::Writer;
use crate::spans::scope_attributes;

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
    /// A one-line summary for a person reading the log. A log backend such
    /// as Loki takes the body as the line, and drops records that share a
    /// stream, a timestamp and a line, so events written at the same moment
    /// need lines that differ.
    pub body: String,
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
    let body = match rule.omission_reason {
        Some(reason) => format!("{} {} ({reason})", rule.action, rule.path),
        None => format!("{} {}", rule.action, rule.path),
    };
    Event {
        at: rule.at,
        name: names::EVENT_TROGONAI_CONTEXT_RULE,
        trace_id: rule.within.trace_id,
        span_id: rule.within.span_id,
        flags: rule.within.flags,
        body,
        attributes,
    }
}

/// Numbers the lines of events that would otherwise share a timestamp and a
/// line, `AGENTS.md`, `AGENTS.md #2`: two files outside the workspace and home
/// are both named by their file name alone, and a log backend that keys on
/// timestamp and line would keep only one of them.
pub fn distinguish(events: &mut [Event]) {
    let mut seen = std::collections::HashMap::<(u64, String), usize>::new();
    for event in events {
        let count = seen.entry((event.at, event.body.clone())).or_insert(0);
        *count += 1;
        if *count > 1 {
            event.body = format!("{} #{count}", event.body);
        }
    }
}

/// The `trogonai.first_output` event for a model request whose first output
/// arrived, under that request's span.
#[must_use]
pub fn first_output(call: &ModelCall) -> Option<Event> {
    let at = call.first_output_at?;
    let mut attributes = Vec::new();
    scope_attributes(&call.scope, &mut attributes);
    Some(Event {
        at,
        name: names::EVENT_TROGONAI_FIRST_OUTPUT,
        trace_id: call.span.context.trace_id,
        span_id: call.span.context.span_id,
        flags: call.span.context.flags,
        body: format!("first output from {} (attempt {})", call.requested_model, call.attempt),
        attributes,
    })
}

/// `LogRecord`: time 1, severity_number 2, body 5, attributes 6, flags 8,
/// trace_id 9, span_id 10, observed_time 11, event_name 12.
fn log_record(event: &Event) -> Writer {
    let mut message = Writer::new();
    message.fixed64(1, event.at);
    message.varint(2, SEVERITY_INFO);
    // `AnyValue`: string 1.
    let mut body = Writer::new();
    body.string_always(1, &event.body);
    message.message(5, body);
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
