//! The core world's `trogonai-telemetry/sink` import as the agent's
//! [`TelemetrySink`].
//!
//! A component has no thread or socket to export from, so the agent hands each
//! finished-operation record to the host, which decides whether and where it
//! goes. The host says once whether it takes records at all; when it does not,
//! the agent gets no sink and records nothing.

use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_telemetry::{
    ContextRuleAction, ContextRuleLoadReason, ContextRuleOmission, ContextRuleScope, ModelCallFailure, ModelPurpose,
    NetworkCallKind, SpanContext, SpanPosition, TelemetryRecord, TelemetryScope, TelemetrySink, ToolKind, ToolOutcome,
    TurnOutcome,
};

use crate::bindings::trogonstack::trogonai_telemetry::{sink, types};

/// Hands every record to the host.
struct WitTelemetrySink;

impl TelemetrySink for WitTelemetrySink {
    fn record(&self, record: TelemetryRecord) {
        sink::submit(&record_out(&record));
    }
}

/// The agent's sink, when the host takes records.
pub(crate) fn host_sink() -> Option<Arc<dyn TelemetrySink>> {
    sink::enabled().then(|| Arc::new(WitTelemetrySink) as Arc<dyn TelemetrySink>)
}

fn unix_nanos(at: std::time::SystemTime) -> u64 {
    at.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|since| u64::try_from(since.as_nanos()).ok())
        .unwrap_or(0)
}

fn nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

fn context_out(context: SpanContext) -> types::SpanContext {
    let trace = context.trace_id.to_bytes();
    let mut high = [0; 8];
    let mut low = [0; 8];
    high.copy_from_slice(&trace[..8]);
    low.copy_from_slice(&trace[8..]);
    types::SpanContext {
        trace_id_high: u64::from_be_bytes(high),
        trace_id_low: u64::from_be_bytes(low),
        span_id: u64::from_be_bytes(context.span_id.to_bytes()),
        trace_flags: context.flags.bits(),
    }
}

fn position_out(position: &SpanPosition) -> types::SpanPosition {
    types::SpanPosition {
        context: context_out(position.context),
        parent: position.parent.map(|parent| u64::from_be_bytes(parent.to_bytes())),
    }
}

fn scope_out(scope: &TelemetryScope) -> types::Scope {
    types::Scope {
        session: scope.session.as_ref().map(|session| session.as_str().to_owned()),
        turn: scope.turn.map(std::num::NonZeroU64::get),
        step: scope.step.map(std::num::NonZeroU64::get),
        subagent: scope.subagent.map(std::num::NonZeroU64::get),
    }
}

const fn outcome_out(outcome: TurnOutcome) -> types::TurnOutcome {
    match outcome {
        TurnOutcome::Completed => types::TurnOutcome::Completed,
        TurnOutcome::Interrupted => types::TurnOutcome::Interrupted,
        TurnOutcome::Failed => types::TurnOutcome::Failed,
        TurnOutcome::Paused => types::TurnOutcome::Paused,
    }
}

const fn purpose_out(purpose: ModelPurpose) -> types::ModelPurpose {
    match purpose {
        ModelPurpose::Agent => types::ModelPurpose::Agent,
        ModelPurpose::Compaction => types::ModelPurpose::Compaction,
        ModelPurpose::Vision => types::ModelPurpose::Vision,
        ModelPurpose::Title => types::ModelPurpose::Title,
        ModelPurpose::PermissionReview => types::ModelPurpose::PermissionReview,
        ModelPurpose::WebSearch => types::ModelPurpose::WebSearch,
        ModelPurpose::Auxiliary => types::ModelPurpose::Auxiliary,
    }
}

const fn failure_out(failure: ModelCallFailure) -> types::ModelCallFailure {
    match failure {
        ModelCallFailure::QuotaExhausted => types::ModelCallFailure::QuotaExhausted,
        ModelCallFailure::Unauthorized => types::ModelCallFailure::Unauthorized,
        ModelCallFailure::RateLimited => types::ModelCallFailure::RateLimited,
        ModelCallFailure::BadRequest => types::ModelCallFailure::BadRequest,
        ModelCallFailure::Upstream => types::ModelCallFailure::Upstream,
        ModelCallFailure::Transport => types::ModelCallFailure::Transport,
        ModelCallFailure::Malformed => types::ModelCallFailure::Malformed,
        ModelCallFailure::Cancelled => types::ModelCallFailure::Cancelled,
    }
}

const fn kind_out(kind: ToolKind) -> types::ToolKind {
    match kind {
        ToolKind::Builtin => types::ToolKind::Builtin,
        ToolKind::Mcp => types::ToolKind::Mcp,
    }
}

const fn tool_outcome_out(outcome: ToolOutcome) -> types::ToolOutcome {
    match outcome {
        ToolOutcome::Succeeded => types::ToolOutcome::Succeeded,
        ToolOutcome::Rejected => types::ToolOutcome::Rejected,
        ToolOutcome::CommandFailed => types::ToolOutcome::CommandFailed,
        ToolOutcome::ToolFailed => types::ToolOutcome::ToolFailed,
        ToolOutcome::RuntimeFailed => types::ToolOutcome::RuntimeFailed,
    }
}

/// One record as the host reads it.
const fn network_kind_out(kind: NetworkCallKind) -> types::NetworkCallKind {
    match kind {
        NetworkCallKind::WebSearch => types::NetworkCallKind::WebSearch,
        NetworkCallKind::WebFetch => types::NetworkCallKind::WebFetch,
    }
}

pub(crate) fn record_out(record: &TelemetryRecord) -> types::TelemetryRecord {
    match record {
        TelemetryRecord::TurnStarted(started) => types::TelemetryRecord::TurnStarted(types::TurnStarted {
            span: position_out(&started.span),
            scope: scope_out(&started.scope),
            started_at: unix_nanos(started.started_at),
            trace_state: started.trace_state.as_ref().map(|state| state.as_str().to_owned()),
            previous_turn: started.previous_turn.map(context_out),
            agent_version: started.agent_version.clone(),
            model_profile: started.model_profile.clone(),
        }),
        TelemetryRecord::TurnFinished(finished) => types::TelemetryRecord::TurnFinished(types::TurnFinished {
            span: position_out(&finished.span),
            scope: scope_out(&finished.scope),
            started_at: unix_nanos(finished.started_at),
            duration_nanos: nanos(finished.duration),
            outcome: outcome_out(finished.outcome),
            agent_version: finished.agent_version.clone(),
            model_profile: finished.model_profile.clone(),
        }),
        TelemetryRecord::ModelCall(call) => types::TelemetryRecord::ModelCall(types::ModelCall {
            span: position_out(&call.span),
            scope: scope_out(&call.scope),
            started_at: unix_nanos(call.started_at),
            duration_nanos: nanos(call.duration),
            first_output_at: call.first_output_at.map(unix_nanos),
            purpose: purpose_out(call.purpose),
            attempt: call.attempt,
            provider: call.provider.clone(),
            requested_model: call.requested_model.clone(),
            response_model: call.response_model.clone(),
            response_id: call.response_id.clone(),
            usage: call.usage.map(|usage| types::TokenUsage {
                input: usage.input_tokens,
                output: usage.output_tokens,
                cache_read: usage.cache_read_tokens,
                cache_write: usage.cache_write_tokens,
                reasoning: usage.reasoning_tokens,
                charged_micros: usage.charged_micros,
            }),
            finish_reason: call.finish_reason.clone(),
            failure: call.failure.map(failure_out),
        }),
        TelemetryRecord::ToolCall(call) => types::TelemetryRecord::ToolCall(types::ToolCall {
            span: position_out(&call.span),
            scope: scope_out(&call.scope),
            started_at: unix_nanos(call.started_at),
            duration_nanos: nanos(call.duration),
            tool: call.tool.as_str().to_owned(),
            call_id: call.call_id.as_str().to_owned(),
            kind: kind_out(call.kind),
            outcome: tool_outcome_out(call.outcome),
            skill: call.skill.as_ref().map(|skill| types::SkillUse {
                name: skill.name.clone(),
                resource: skill.resource.clone(),
            }),
        }),
        TelemetryRecord::NetworkCall(call) => types::TelemetryRecord::NetworkCall(types::NetworkCall {
            span: position_out(&call.span),
            scope: scope_out(&call.scope),
            started_at: unix_nanos(call.started_at),
            duration_nanos: nanos(call.duration),
            kind: network_kind_out(call.kind),
            status: call.status,
            failure: call.failure.clone(),
        }),
        TelemetryRecord::ContextRule(rule) => types::TelemetryRecord::ContextRule(types::ContextRule {
            within: context_out(rule.within),
            scope: scope_out(&rule.scope),
            at: unix_nanos(rule.at),
            path: rule.path.clone(),
            rule_scope: rule.rule_scope.map(rule_scope_out),
            load_reason: match rule.load_reason {
                ContextRuleLoadReason::TurnStart => types::ContextRuleLoadReason::TurnStart,
                ContextRuleLoadReason::ToolTarget => types::ContextRuleLoadReason::ToolTarget,
            },
            action: rule_action_out(&rule.action),
        }),
    }
}

const fn rule_scope_out(scope: ContextRuleScope) -> types::ContextRuleScope {
    match scope {
        ContextRuleScope::Global => types::ContextRuleScope::Global,
        ContextRuleScope::Ancestor => types::ContextRuleScope::Ancestor,
        ContextRuleScope::Workspace => types::ContextRuleScope::Workspace,
        ContextRuleScope::Subtree => types::ContextRuleScope::Subtree,
    }
}

fn rule_action_out(action: &ContextRuleAction) -> types::ContextRuleAction {
    match action {
        ContextRuleAction::Loaded { bytes, revision } => types::ContextRuleAction::Loaded(types::ContextRuleLoaded {
            bytes: *bytes,
            revision: revision.clone(),
        }),
        ContextRuleAction::Truncated {
            bytes,
            observed_bytes,
            revision,
        } => types::ContextRuleAction::Truncated(types::ContextRuleTruncated {
            bytes: *bytes,
            observed_bytes: *observed_bytes,
            revision: revision.clone(),
        }),
        ContextRuleAction::Omitted(reason) => types::ContextRuleAction::Omitted(match reason {
            ContextRuleOmission::HomeUnavailable => types::ContextRuleOmission::HomeUnavailable,
            ContextRuleOmission::HomeOutsideWorkspace => types::ContextRuleOmission::HomeOutsideWorkspace,
            ContextRuleOmission::UnsafeTarget => types::ContextRuleOmission::UnsafeTarget,
            ContextRuleOmission::Unreadable => types::ContextRuleOmission::Unreadable,
            ContextRuleOmission::Oversized => types::ContextRuleOmission::Oversized,
            ContextRuleOmission::NonRegular => types::ContextRuleOmission::NonRegular,
            ContextRuleOmission::Symlink => types::ContextRuleOmission::Symlink,
            ContextRuleOmission::SelectionCap => types::ContextRuleOmission::SelectionCap,
            ContextRuleOmission::TotalLimit => types::ContextRuleOmission::TotalLimit,
        }),
    }
}
