//! The core world's `trogonai-telemetry/sink` import as the agent's
//! [`TelemetrySink`].
//!
//! A component has no thread or socket to export from, so the agent hands each
//! finished-operation record to the host, which decides whether and where it
//! goes. The host says once whether it takes records at all; when it does not,
//! the agent gets no sink and records nothing.

use std::collections::{HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use trogonai_harness_telemetry::{
    ContextRuleAction, ContextRuleLoadReason, ContextRuleOmission, ContextRuleScope, ModelCallFailure, ModelPurpose,
    NetworkCallKind, NetworkCallRecord, SpanContext, SpanPosition, TelemetryRecord, TelemetryScope, TelemetrySink,
    ToolKind, ToolOutcome, TurnOutcome,
};

use crate::bindings::trogonstack::trogonai_telemetry::{sink, types};
use crate::bindings::wasi::clocks::monotonic_clock;

const DEFAULT_WINDOW_LIMIT: usize = 4096;
const DEFAULT_WINDOW_NANOS: u64 = 10_000_000_000;
const DEFAULT_DEDUPE_CAPACITY: usize = 4096;
const MAX_IDENTIFIER_BYTES: usize = 128;
const MAX_SHORT_LABEL_BYTES: usize = 64;
const MAX_CONTEXT_PATH_BYTES: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ContextRuleActionKey {
    Loaded,
    Truncated,
    Omitted(ContextRuleOmission),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum DedupeKey {
    TurnStarted([u8; 16], [u8; 8]),
    TurnFinished([u8; 16], [u8; 8]),
    ModelCallSpan([u8; 16], [u8; 8]),
    ModelCallResponse {
        trace_id: [u8; 16],
        provider: Option<String>,
        response_id: String,
    },
    ToolCall([u8; 16], [u8; 8]),
    NetworkCall([u8; 16], [u8; 8]),
    ContextRule {
        trace_id: [u8; 16],
        span_id: [u8; 8],
        path: String,
        load_reason: u8,
        action: ContextRuleActionKey,
    },
}

struct GateState {
    window_limit: usize,
    window_nanos: u64,
    window_start: Option<u64>,
    accepted_in_window: usize,
    dedupe_capacity: usize,
    seen_set: HashSet<DedupeKey>,
    seen_order: VecDeque<DedupeKey>,
    failed: bool,
}

impl GateState {
    fn new(window_limit: usize, window_nanos: u64, dedupe_capacity: usize) -> Self {
        Self {
            window_limit,
            window_nanos,
            window_start: None,
            accepted_in_window: 0,
            dedupe_capacity,
            seen_set: HashSet::new(),
            seen_order: VecDeque::new(),
            failed: false,
        }
    }

    fn admit(&mut self, primary: DedupeKey, secondary: Option<DedupeKey>, now_nanos: u64) -> bool {
        if self.failed || self.window_limit == 0 {
            return false;
        }
        match self.window_start {
            None => {
                self.window_start = Some(now_nanos);
                self.accepted_in_window = 0;
            }
            Some(start) if now_nanos.saturating_sub(start) >= self.window_nanos => {
                self.window_start = Some(now_nanos);
                self.accepted_in_window = 0;
            }
            Some(_) => {}
        }
        if self.seen_set.contains(&primary) || secondary.as_ref().is_some_and(|key| self.seen_set.contains(key)) {
            return false;
        }
        if self.accepted_in_window >= self.window_limit {
            return false;
        }
        self.remember(primary);
        if let Some(secondary) = secondary {
            self.remember(secondary);
        }
        self.accepted_in_window += 1;
        true
    }

    fn remember(&mut self, key: DedupeKey) {
        if self.dedupe_capacity == 0 || self.seen_set.contains(&key) {
            return;
        }
        if self.seen_order.len() >= self.dedupe_capacity
            && let Some(oldest) = self.seen_order.pop_front()
        {
            self.seen_set.remove(&oldest);
        }
        self.seen_order.push_back(key.clone());
        self.seen_set.insert(key);
    }
}

/// Hands bounded, deduplicated, sanitized records to the host.
struct GuestTelemetrySink<S, C> {
    submit: S,
    now_nanos: C,
    failed: AtomicBool,
    gate: Mutex<GateState>,
}

impl<S, C> GuestTelemetrySink<S, C> {
    fn new(submit: S, now_nanos: C, window_limit: usize, window_nanos: u64, dedupe_capacity: usize) -> Self {
        Self {
            submit,
            now_nanos,
            failed: AtomicBool::new(false),
            gate: Mutex::new(GateState::new(window_limit, window_nanos, dedupe_capacity)),
        }
    }
}

impl<S, C> TelemetrySink for GuestTelemetrySink<S, C>
where
    S: Fn(&types::TelemetryRecord) + Send + Sync,
    C: Fn() -> u64 + Send + Sync,
{
    fn record(&self, record: TelemetryRecord) {
        if self.failed.load(Ordering::Acquire) {
            return;
        }
        let Some((wire, primary, secondary)) = record_out_checked(&record) else {
            return;
        };
        let admitted = {
            let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
            gate.admit(primary, secondary, (self.now_nanos)())
        };
        if !admitted {
            return;
        }
        if catch_unwind(AssertUnwindSafe(|| (self.submit)(&wire))).is_err() {
            self.failed.store(true, Ordering::Release);
            self.gate.lock().unwrap_or_else(PoisonError::into_inner).failed = true;
        }
    }
}

/// The agent's sink, when the host takes records.
pub(crate) fn host_sink() -> Option<Arc<dyn TelemetrySink>> {
    host_sink_with(
        sink::enabled,
        sink::submit,
        monotonic_clock::now,
        DEFAULT_WINDOW_LIMIT,
        DEFAULT_WINDOW_NANOS,
        DEFAULT_DEDUPE_CAPACITY,
    )
}

fn host_sink_with<E, S, C>(
    enabled: E,
    submit: S,
    now_nanos: C,
    window_limit: usize,
    window_nanos: u64,
    dedupe_capacity: usize,
) -> Option<Arc<dyn TelemetrySink>>
where
    E: FnOnce() -> bool,
    S: Fn(&types::TelemetryRecord) + Send + Sync + 'static,
    C: Fn() -> u64 + Send + Sync + 'static,
{
    enabled().then(|| {
        Arc::new(GuestTelemetrySink::new(
            submit,
            now_nanos,
            window_limit,
            window_nanos,
            dedupe_capacity,
        )) as Arc<dyn TelemetrySink>
    })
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

fn is_sha256_hex(raw: &str) -> bool {
    raw.len() == 64 && raw.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_agent_version(raw: &Option<String>) -> Option<String> {
    raw.as_ref()
        .filter(|value| value.strip_prefix("sha256:").is_some_and(is_sha256_hex))
        .cloned()
}

fn valid_identifier(raw: &str, max_bytes: usize) -> bool {
    !raw.is_empty()
        && raw.len() <= max_bytes
        && !raw.starts_with(['/', '\\'])
        && raw.as_bytes().get(1) != Some(&b':')
        && !raw.contains("..")
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'/' | b':' | b'@' | b'+'))
}

fn optional_identifier(raw: &Option<String>, max_bytes: usize) -> Option<String> {
    raw.as_ref().filter(|value| valid_identifier(value, max_bytes)).cloned()
}

fn valid_short_label(raw: &Option<String>) -> Option<String> {
    raw.as_ref()
        .filter(|value| {
            !value.is_empty()
                && value.len() <= MAX_SHORT_LABEL_BYTES
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        })
        .cloned()
}

fn valid_context_path(path: &str) -> bool {
    if path.is_empty()
        || path.len() > MAX_CONTEXT_PATH_BYTES
        || path.starts_with(['/', '\\'])
        || path.as_bytes().get(1) == Some(&b':')
        || path.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
    {
        return false;
    }
    if path.starts_with('~') && path != "~" && !path.starts_with("~/") {
        return false;
    }
    !path.split(['/', '\\']).any(|segment| segment == "..")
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

const fn network_kind_out(kind: NetworkCallKind) -> types::NetworkCallKind {
    match kind {
        NetworkCallKind::WebSearch => types::NetworkCallKind::WebSearch,
        NetworkCallKind::WebFetch => types::NetworkCallKind::WebFetch,
    }
}

fn usage_out(usage: trogonai_harness_types::ProviderUsage) -> Option<types::TokenUsage> {
    (usage.input_tokens.is_some()
        || usage.output_tokens.is_some()
        || usage.cache_read_tokens.is_some()
        || usage.cache_write_tokens.is_some()
        || usage.reasoning_tokens.is_some()
        || usage.charged_micros.is_some())
    .then_some(types::TokenUsage {
        input: usage.input_tokens,
        output: usage.output_tokens,
        cache_read: usage.cache_read_tokens,
        cache_write: usage.cache_write_tokens,
        reasoning: usage.reasoning_tokens,
        charged_micros: usage.charged_micros,
    })
}

fn record_out_checked(record: &TelemetryRecord) -> Option<(types::TelemetryRecord, DedupeKey, Option<DedupeKey>)> {
    match record {
        TelemetryRecord::TurnStarted(started) => {
            let key = DedupeKey::TurnStarted(
                started.span.context.trace_id.to_bytes(),
                started.span.context.span_id.to_bytes(),
            );
            Some((
                types::TelemetryRecord::TurnStarted(types::TurnStarted {
                    span: position_out(&started.span),
                    scope: scope_out(&started.scope),
                    started_at: unix_nanos(started.started_at),
                    trace_state: started.trace_state.as_ref().map(|state| state.as_str().to_owned()),
                    previous_turn: started.previous_turn.map(context_out),
                    agent_version: valid_agent_version(&started.agent_version),
                    model_profile: optional_identifier(&started.model_profile, MAX_IDENTIFIER_BYTES),
                }),
                key,
                None,
            ))
        }
        TelemetryRecord::TurnFinished(finished) => {
            let key = DedupeKey::TurnFinished(
                finished.span.context.trace_id.to_bytes(),
                finished.span.context.span_id.to_bytes(),
            );
            Some((
                types::TelemetryRecord::TurnFinished(types::TurnFinished {
                    span: position_out(&finished.span),
                    scope: scope_out(&finished.scope),
                    started_at: unix_nanos(finished.started_at),
                    duration_nanos: nanos(finished.duration),
                    outcome: outcome_out(finished.outcome),
                    agent_version: valid_agent_version(&finished.agent_version),
                    model_profile: optional_identifier(&finished.model_profile, MAX_IDENTIFIER_BYTES),
                }),
                key,
                None,
            ))
        }
        TelemetryRecord::ModelCall(call) => {
            if call.attempt == 0 || !valid_identifier(&call.requested_model, MAX_IDENTIFIER_BYTES) {
                return None;
            }
            let started_at = unix_nanos(call.started_at);
            let provider = valid_short_label(&call.provider);
            let response_id = optional_identifier(&call.response_id, MAX_IDENTIFIER_BYTES);
            let trace_id = call.span.context.trace_id.to_bytes();
            let span_id = call.span.context.span_id.to_bytes();
            let secondary = response_id.as_ref().map(|id| DedupeKey::ModelCallResponse {
                trace_id,
                provider: provider.clone(),
                response_id: id.clone(),
            });
            Some((
                types::TelemetryRecord::ModelCall(types::ModelCall {
                    span: position_out(&call.span),
                    scope: scope_out(&call.scope),
                    started_at,
                    duration_nanos: nanos(call.duration),
                    first_output_at: call
                        .first_output_at
                        .map(unix_nanos)
                        .filter(|first| *first >= started_at),
                    purpose: purpose_out(call.purpose),
                    attempt: call.attempt,
                    provider,
                    requested_model: call.requested_model.clone(),
                    response_model: optional_identifier(&call.response_model, MAX_IDENTIFIER_BYTES),
                    response_id,
                    usage: call.usage.and_then(usage_out),
                    finish_reason: valid_short_label(&call.finish_reason),
                    failure: call.failure.map(failure_out),
                }),
                DedupeKey::ModelCallSpan(trace_id, span_id),
                secondary,
            ))
        }
        TelemetryRecord::ToolCall(call) => {
            if !valid_identifier(call.tool.as_str(), MAX_IDENTIFIER_BYTES)
                || !valid_identifier(call.call_id.as_str(), MAX_IDENTIFIER_BYTES)
            {
                return None;
            }
            let key = DedupeKey::ToolCall(
                call.span.context.trace_id.to_bytes(),
                call.span.context.span_id.to_bytes(),
            );
            Some((
                types::TelemetryRecord::ToolCall(types::ToolCall {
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
                key,
                None,
            ))
        }
        TelemetryRecord::NetworkCall(call) => {
            let key = DedupeKey::NetworkCall(
                call.span.context.trace_id.to_bytes(),
                call.span.context.span_id.to_bytes(),
            );
            Some((
                types::TelemetryRecord::NetworkCall(types::NetworkCall {
                    span: position_out(&call.span),
                    scope: scope_out(&call.scope),
                    started_at: unix_nanos(call.started_at),
                    duration_nanos: nanos(call.duration),
                    kind: network_kind_out(call.kind),
                    status: call.status,
                    failure: call.failure.as_deref().and_then(NetworkCallRecord::failure_name),
                }),
                key,
                None,
            ))
        }
        TelemetryRecord::ContextRule(rule) => {
            if !valid_context_path(&rule.path) {
                return None;
            }
            let action = rule_action_out(&rule.action)?;
            let action_key = match rule.action {
                ContextRuleAction::Loaded { .. } => ContextRuleActionKey::Loaded,
                ContextRuleAction::Truncated { .. } => ContextRuleActionKey::Truncated,
                ContextRuleAction::Omitted(reason) => ContextRuleActionKey::Omitted(reason),
            };
            let key = DedupeKey::ContextRule {
                trace_id: rule.within.trace_id.to_bytes(),
                span_id: rule.within.span_id.to_bytes(),
                path: rule.path.clone(),
                load_reason: match rule.load_reason {
                    ContextRuleLoadReason::TurnStart => 0,
                    ContextRuleLoadReason::ToolTarget => 1,
                },
                action: action_key,
            };
            Some((
                types::TelemetryRecord::ContextRule(types::ContextRule {
                    within: context_out(rule.within),
                    scope: scope_out(&rule.scope),
                    at: unix_nanos(rule.at),
                    path: rule.path.clone(),
                    rule_scope: rule.rule_scope.map(rule_scope_out),
                    load_reason: match rule.load_reason {
                        ContextRuleLoadReason::TurnStart => types::ContextRuleLoadReason::TurnStart,
                        ContextRuleLoadReason::ToolTarget => types::ContextRuleLoadReason::ToolTarget,
                    },
                    action,
                }),
                key,
                None,
            ))
        }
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

fn rule_action_out(action: &ContextRuleAction) -> Option<types::ContextRuleAction> {
    Some(match action {
        ContextRuleAction::Loaded { bytes, revision } => {
            if !is_sha256_hex(revision) {
                return None;
            }
            types::ContextRuleAction::Loaded(types::ContextRuleLoaded {
                bytes: *bytes,
                revision: revision.clone(),
            })
        }
        ContextRuleAction::Truncated {
            bytes,
            observed_bytes,
            revision,
        } => {
            if bytes > observed_bytes || !is_sha256_hex(revision) {
                return None;
            }
            types::ContextRuleAction::Truncated(types::ContextRuleTruncated {
                bytes: *bytes,
                observed_bytes: *observed_bytes,
                revision: revision.clone(),
            })
        }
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
    })
}

#[cfg(test)]
mod tests {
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
        let (types::TelemetryRecord::ModelCall(wire), _, _) =
            record_out_checked(&record).expect("sanitized model call")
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
            path: "/Users/dev/secret/AGENTS.md".to_owned(),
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
}
