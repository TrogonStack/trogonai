//! A client's position in a trace, as it sent it with a prompt.
//!
//! W3C Trace Context travels in a request's `_meta` under the root keys
//! `traceparent` and `tracestate`, the same keys MCP reserves (SEP-414) and
//! the ACP `_meta` propagation proposal reserves, so one piece of client
//! instrumentation serves both protocols. A prompt that carries a valid
//! `traceparent` continues the client's trace; one with none, or with a value
//! the recommendation says not to continue, starts its own. A bad value is
//! never an error: a client's tracing must not be able to fail its prompt.

use std::sync::Arc;

use serde_json::Value;
use trogonai_harness_agent::turn_telemetry::{RemoteParent, SessionTelemetry};
use trogonai_harness_telemetry::{SpanContext, TelemetrySink, TraceState};

use crate::prompt_seam::PromptHandles;

/// The session's telemetry, built the first time anything in it is reported.
///
/// One per session, kept on the session state the prompt handles share, so
/// each turn links to the one before and a `/compact` reports under the same
/// session.
pub fn session_telemetry<Transport>(
    handles: &PromptHandles<Transport>,
    sink: &Arc<dyn TelemetrySink>,
) -> Arc<SessionTelemetry> {
    Arc::clone(handles.session.telemetry.borrow_mut().get_or_insert_with(|| {
        Arc::new(
            SessionTelemetry::new(
                Arc::clone(sink),
                Arc::clone(&handles.host.entropy),
                Arc::clone(&handles.host.clock),
            )
            .for_session(handles.session.session_id.clone()),
        )
    }))
}

/// The client's span and `tracestate`, when `params._meta` carries a
/// `traceparent` the turn can continue.
#[must_use]
pub fn remote_parent(params: Option<&Value>) -> Option<RemoteParent> {
    let meta = params?.get("_meta")?;
    let context = SpanContext::from_traceparent(meta.get("traceparent")?.as_str()?).ok()?;
    let trace_state = meta.get("tracestate").and_then(Value::as_str).and_then(TraceState::new);
    Some(RemoteParent { context, trace_state })
}

#[cfg(test)]
mod tests;
