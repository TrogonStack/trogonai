#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! What the agent reports about its own work, for whoever embeds it to export.
//!
//! The harness records; it never exports. A library that opened its own
//! connection to a collector would decide the destination, the service name and
//! the sampling for every application that links it, and those are the
//! application's decisions. So this crate stops at three things:
//!
//! - [`context`]: W3C Trace Context, so a turn can continue a trace a client
//!   started and hand its own position on to the services it calls.
//! - [`record`]: one record per finished operation (a turn, a model request, a
//!   tool call), carrying its span position and nothing a person typed.
//! - [`sink`]: the seam records leave through. An application that wants
//!   OpenTelemetry installs a sink that exports; one that does not leaves the
//!   default, which drops everything.
//!
//! Nothing here reads a clock or draws randomness on its own. Times arrive in
//! the records and span identities come from the host's [`Entropy`], so the
//! crate builds for `wasm32-unknown-unknown` with the rest of the core.
//!
//! [`Entropy`]: trogonai_harness_host::Entropy

#![forbid(unsafe_code)]

pub mod context;
pub mod record;
pub mod sink;

pub use context::{InvalidTraceParentError, SpanContext, SpanId, SpanMint, TraceFlags, TraceId, TraceState};
pub use record::{
    ContextRuleAction, ContextRuleLoadReason, ContextRuleOmission, ContextRuleRecord, ContextRuleScope,
    ModelCallFailure, ModelCallRecord, ModelPurpose, NetworkCallKind, NetworkCallRecord, SpanPosition, TelemetryRecord,
    TelemetryScope, ToolCallRecord, ToolKind, ToolOutcome, TurnFinishedRecord, TurnOutcome, TurnStartedRecord,
};
pub use sink::{CapturingTelemetrySink, NoTelemetry, TelemetrySink};
