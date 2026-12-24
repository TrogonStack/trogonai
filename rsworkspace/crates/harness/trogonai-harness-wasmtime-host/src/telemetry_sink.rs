//! The `trogonai-telemetry/sink` import: records from the component, handed to
//! the application's [`TelemetrySink`].
//!
//! The component records and never exports, because it has no thread or socket
//! to export from. The host converts each record back into the harness's own
//! type and gives it to whatever sink the application configured, the same
//! sink a native agent would record into. A record the guest built badly (a
//! zero id, an empty tool name) is dropped: the import never fails, and
//! telemetry must not stop a turn.

use std::num::NonZeroU64;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use trogonai_harness_telemetry::{
    ContextRuleAction, ContextRuleLoadReason, ContextRuleOmission, ContextRuleRecord, ContextRuleScope,
    ModelCallFailure, ModelCallRecord, ModelPurpose, NetworkCallKind, NetworkCallRecord, SpanContext, SpanId,
    SpanPosition, TelemetryRecord, TelemetryScope, ToolCallRecord, ToolKind, ToolOutcome, TraceFlags, TraceId,
    TraceState, TurnFinishedRecord, TurnOutcome, TurnStartedRecord,
};
use trogonai_harness_types::{ProviderUsage, SessionId, ToolCallId, ToolName};

use crate::HostState;
use crate::core::trogonstack::trogonai_telemetry::{sink, types};

impl sink::Host for HostState {
    fn enabled(&mut self) -> bool {
        self.telemetry.is_some()
    }

    fn submit(&mut self, entry: types::TelemetryRecord) {
        if let Some(sink) = &self.telemetry
            && let Some(record) = record_in(entry)
        {
            sink.record(record);
        }
    }
}

fn unix(nanos: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_nanos(nanos)
}

fn context_in(context: types::SpanContext) -> Option<SpanContext> {
    let mut trace = [0; 16];
    trace[..8].copy_from_slice(&context.trace_id_high.to_be_bytes());
    trace[8..].copy_from_slice(&context.trace_id_low.to_be_bytes());
    Some(SpanContext {
        trace_id: TraceId::from_bytes(trace)?,
        span_id: SpanId::from_bytes(context.span_id.to_be_bytes())?,
        flags: TraceFlags::from_bits(context.trace_flags),
    })
}

fn position_in(position: types::SpanPosition) -> Option<SpanPosition> {
    let parent = match position.parent {
        Some(parent) => Some(SpanId::from_bytes(parent.to_be_bytes())?),
        None => None,
    };
    Some(SpanPosition {
        context: context_in(position.context)?,
        parent,
    })
}

fn scope_in(scope: types::Scope) -> TelemetryScope {
    TelemetryScope {
        // A session id the harness would not accept is left out rather than
        // costing the whole record.
        session: scope.session.and_then(|session| SessionId::new(session).ok()),
        turn: scope.turn.and_then(NonZeroU64::new),
        step: scope.step.and_then(NonZeroU64::new),
        subagent: scope.subagent.and_then(NonZeroU64::new),
    }
}

const fn outcome_in(outcome: types::TurnOutcome) -> TurnOutcome {
    match outcome {
        types::TurnOutcome::Completed => TurnOutcome::Completed,
        types::TurnOutcome::Interrupted => TurnOutcome::Interrupted,
        types::TurnOutcome::Failed => TurnOutcome::Failed,
        types::TurnOutcome::Paused => TurnOutcome::Paused,
    }
}

const fn purpose_in(purpose: types::ModelPurpose) -> ModelPurpose {
    match purpose {
        types::ModelPurpose::Agent => ModelPurpose::Agent,
        types::ModelPurpose::Compaction => ModelPurpose::Compaction,
        types::ModelPurpose::Vision => ModelPurpose::Vision,
        types::ModelPurpose::Title => ModelPurpose::Title,
        types::ModelPurpose::PermissionReview => ModelPurpose::PermissionReview,
        types::ModelPurpose::WebSearch => ModelPurpose::WebSearch,
        types::ModelPurpose::Auxiliary => ModelPurpose::Auxiliary,
    }
}

const fn failure_in(failure: types::ModelCallFailure) -> ModelCallFailure {
    match failure {
        types::ModelCallFailure::QuotaExhausted => ModelCallFailure::QuotaExhausted,
        types::ModelCallFailure::Unauthorized => ModelCallFailure::Unauthorized,
        types::ModelCallFailure::RateLimited => ModelCallFailure::RateLimited,
        types::ModelCallFailure::BadRequest => ModelCallFailure::BadRequest,
        types::ModelCallFailure::Upstream => ModelCallFailure::Upstream,
        types::ModelCallFailure::Transport => ModelCallFailure::Transport,
        types::ModelCallFailure::Malformed => ModelCallFailure::Malformed,
        types::ModelCallFailure::Cancelled => ModelCallFailure::Cancelled,
    }
}

const fn kind_in(kind: types::ToolKind) -> ToolKind {
    match kind {
        types::ToolKind::Builtin => ToolKind::Builtin,
        types::ToolKind::Mcp => ToolKind::Mcp,
    }
}

const fn tool_outcome_in(outcome: types::ToolOutcome) -> ToolOutcome {
    match outcome {
        types::ToolOutcome::Succeeded => ToolOutcome::Succeeded,
        types::ToolOutcome::Rejected => ToolOutcome::Rejected,
        types::ToolOutcome::CommandFailed => ToolOutcome::CommandFailed,
        types::ToolOutcome::ToolFailed => ToolOutcome::ToolFailed,
        types::ToolOutcome::RuntimeFailed => ToolOutcome::RuntimeFailed,
    }
}

/// One record from the component, or `None` when it names an id the harness
/// would never mint.
const fn network_kind_in(kind: types::NetworkCallKind) -> NetworkCallKind {
    match kind {
        types::NetworkCallKind::WebSearch => NetworkCallKind::WebSearch,
        types::NetworkCallKind::WebFetch => NetworkCallKind::WebFetch,
    }
}

fn record_in(record: types::TelemetryRecord) -> Option<TelemetryRecord> {
    Some(match record {
        types::TelemetryRecord::TurnStarted(started) => TelemetryRecord::TurnStarted(TurnStartedRecord {
            span: position_in(started.span)?,
            scope: scope_in(started.scope),
            started_at: unix(started.started_at),
            trace_state: started.trace_state.as_deref().and_then(TraceState::new),
            previous_turn: started.previous_turn.and_then(context_in),
            agent_version: started.agent_version,
            model_profile: started.model_profile,
        }),
        types::TelemetryRecord::TurnFinished(finished) => TelemetryRecord::TurnFinished(TurnFinishedRecord {
            span: position_in(finished.span)?,
            scope: scope_in(finished.scope),
            started_at: unix(finished.started_at),
            duration: Duration::from_nanos(finished.duration_nanos),
            outcome: outcome_in(finished.outcome),
            agent_version: finished.agent_version,
            model_profile: finished.model_profile,
        }),
        types::TelemetryRecord::ModelCall(call) => TelemetryRecord::ModelCall(Box::new(ModelCallRecord {
            span: position_in(call.span)?,
            scope: scope_in(call.scope),
            started_at: unix(call.started_at),
            duration: Duration::from_nanos(call.duration_nanos),
            first_output_at: call.first_output_at.map(unix),
            purpose: purpose_in(call.purpose),
            attempt: call.attempt,
            provider: call.provider,
            requested_model: call.requested_model,
            response_model: call.response_model,
            response_id: call.response_id,
            usage: call.usage.map(|usage| ProviderUsage {
                input_tokens: usage.input,
                output_tokens: usage.output,
                cache_read_tokens: usage.cache_read,
                cache_write_tokens: usage.cache_write,
                reasoning_tokens: usage.reasoning,
                charged_micros: usage.charged_micros,
            }),
            finish_reason: call.finish_reason,
            failure: call.failure.map(failure_in),
        })),
        types::TelemetryRecord::ToolCall(call) => TelemetryRecord::ToolCall(ToolCallRecord {
            span: position_in(call.span)?,
            scope: scope_in(call.scope),
            started_at: unix(call.started_at),
            duration: Duration::from_nanos(call.duration_nanos),
            tool: ToolName::new(call.tool).ok()?,
            call_id: ToolCallId::new(call.call_id).ok()?,
            kind: kind_in(call.kind),
            outcome: tool_outcome_in(call.outcome),
            // What the component reports leaves the machine: only names a
            // skill could have are kept, never a host path.
            skill: call
                .skill
                .and_then(|skill| trogonai_harness_skills::skill_use(&skill.name, skill.resource.as_deref())),
        }),
        types::TelemetryRecord::NetworkCall(call) => {
            TelemetryRecord::NetworkCall(NetworkCallRecord {
                span: position_in(call.span)?,
                scope: scope_in(call.scope),
                started_at: unix(call.started_at),
                duration: Duration::from_nanos(call.duration_nanos),
                kind: network_kind_in(call.kind),
                status: call.status,
                // The component names the failure; the host keeps it short
                // and closed, because it becomes a metric label.
                failure: call.failure.as_deref().and_then(NetworkCallRecord::failure_name),
            })
        }
        types::TelemetryRecord::ContextRule(rule) => {
            // The path leaves the machine, so one that names it is dropped
            // here rather than trusted to the component.
            if rule.path.starts_with(['/', '\\']) || rule.path.as_bytes().get(1) == Some(&b':') {
                return None;
            }
            TelemetryRecord::ContextRule(ContextRuleRecord {
                within: context_in(rule.within)?,
                scope: scope_in(rule.scope),
                at: unix(rule.at),
                path: rule.path,
                rule_scope: rule.rule_scope.map(rule_scope_in),
                load_reason: match rule.load_reason {
                    types::ContextRuleLoadReason::TurnStart => ContextRuleLoadReason::TurnStart,
                    types::ContextRuleLoadReason::ToolTarget => ContextRuleLoadReason::ToolTarget,
                },
                action: rule_action_in(rule.action),
            })
        }
    })
}

const fn rule_scope_in(scope: types::ContextRuleScope) -> ContextRuleScope {
    match scope {
        types::ContextRuleScope::Global => ContextRuleScope::Global,
        types::ContextRuleScope::Ancestor => ContextRuleScope::Ancestor,
        types::ContextRuleScope::Workspace => ContextRuleScope::Workspace,
        types::ContextRuleScope::Subtree => ContextRuleScope::Subtree,
    }
}

fn rule_action_in(action: types::ContextRuleAction) -> ContextRuleAction {
    match action {
        types::ContextRuleAction::Loaded(shown) => ContextRuleAction::Loaded {
            bytes: shown.bytes,
            revision: shown.revision,
        },
        types::ContextRuleAction::Truncated(cut) => ContextRuleAction::Truncated {
            bytes: cut.bytes,
            observed_bytes: cut.observed_bytes,
            revision: cut.revision,
        },
        types::ContextRuleAction::Omitted(reason) => ContextRuleAction::Omitted(match reason {
            types::ContextRuleOmission::HomeUnavailable => ContextRuleOmission::HomeUnavailable,
            types::ContextRuleOmission::HomeOutsideWorkspace => ContextRuleOmission::HomeOutsideWorkspace,
            types::ContextRuleOmission::UnsafeTarget => ContextRuleOmission::UnsafeTarget,
            types::ContextRuleOmission::Unreadable => ContextRuleOmission::Unreadable,
            types::ContextRuleOmission::Oversized => ContextRuleOmission::Oversized,
            types::ContextRuleOmission::NonRegular => ContextRuleOmission::NonRegular,
            types::ContextRuleOmission::Symlink => ContextRuleOmission::Symlink,
            types::ContextRuleOmission::SelectionCap => ContextRuleOmission::SelectionCap,
            types::ContextRuleOmission::TotalLimit => ContextRuleOmission::TotalLimit,
        }),
    }
}

#[cfg(test)]
mod tests;
