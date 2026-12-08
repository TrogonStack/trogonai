//! The agent's side of telemetry: where each turn's spans sit and what it reports.
//!
//! A [`SessionTelemetry`] belongs to whoever runs the session and holds the
//! sink an application installed. Each turn takes a [`TurnTelemetry`] from it,
//! carried beside the turn's [`crate::observation::Observation`] the same way,
//! and the loop reports through that: the turn opening and ending, every model
//! request, every tool call. With no `TurnTelemetry` the loop reports nothing
//! and does no extra work.
//!
//! Records leave synchronously. The sink decides whether to buffer, export or
//! drop; the turn never waits on it.

use std::collections::{HashMap, HashSet};
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use trogonai_harness_host::{Clock, Entropy, TraceContext};
use trogonai_harness_telemetry::{
    ContextRuleAction, ContextRuleLoadReason, ContextRuleOmission, ContextRuleRecord, ModelCallFailure,
    ModelCallRecord, ModelPurpose as SpanPurpose, NetworkCallKind, NetworkCallRecord, SpanContext, SpanMint,
    SpanPosition, TelemetryRecord, TelemetryScope, TelemetrySink, ToolCallRecord, ToolKind, ToolOutcome, TraceState,
    TurnFinishedRecord, TurnOutcome, TurnStartedRecord,
};
use trogonai_harness_types::web::{ToolNetworkCall, ToolNetworkCallKind};
use trogonai_harness_types::{ContentHash, ModelProfile, ProviderUsage, SessionId, ToolCall, ToolCallId};

use crate::context_rule_report::ContextRuleReport;
use crate::finalization::PromptOutcome;
use crate::observation::ModelPurpose;

/// What one session reports through, and the last turn it reported.
pub struct SessionTelemetry {
    sink: Arc<dyn TelemetrySink>,
    entropy: Arc<dyn Entropy>,
    clock: Arc<dyn Clock>,
    session: Option<SessionId>,
    previous_turn: Mutex<Option<SpanContext>>,
}

impl SessionTelemetry {
    /// Reports through `sink`, drawing span identities from `entropy` and
    /// timing turns against `clock`.
    #[must_use]
    pub fn new(sink: Arc<dyn TelemetrySink>, entropy: Arc<dyn Entropy>, clock: Arc<dyn Clock>) -> Self {
        Self {
            sink,
            entropy,
            clock,
            session: None,
            previous_turn: Mutex::new(None),
        }
    }

    /// Names the session every record belongs to.
    #[must_use]
    pub fn for_session(mut self, session: SessionId) -> Self {
        self.session = Some(session);
        self
    }

    /// The telemetry for turn `turn`.
    ///
    /// With a `parent` the turn continues the caller's trace, as a client that
    /// sent `traceparent` asked; without one it starts a trace of its own,
    /// linked to the session's previous turn.
    #[must_use]
    pub fn turn(&self, turn: NonZeroU64, parent: Option<RemoteParent>) -> TurnTelemetry {
        let mint = SpanMint::new(&*self.entropy);
        let (span, trace_state) = match parent {
            Some(parent) => (
                SpanPosition {
                    context: mint.child_of(&parent.context),
                    parent: Some(parent.context.span_id),
                },
                parent.trace_state,
            ),
            None => (
                SpanPosition {
                    context: mint.root(),
                    parent: None,
                },
                None,
            ),
        };
        let previous_turn = self
            .previous_turn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(span.context);
        TurnTelemetry {
            sink: Arc::clone(&self.sink),
            entropy: Arc::clone(&self.entropy),
            clock: Arc::clone(&self.clock),
            session: self.session.clone(),
            turn: Some(turn),
            subagent: None,
            detached: false,
            span,
            trace_state,
            previous_turn,
            opened: Mutex::new(None),
            finished: AtomicBool::new(false),
            tools: Mutex::new(HashMap::new()),
            reported: Mutex::new(HashMap::new()),
            omitted_rules: Mutex::new(HashSet::new()),
        }
    }

    /// Telemetry for model requests made outside any turn, such as the
    /// summary a `/compact` asks for.
    ///
    /// Each request becomes the root span of a trace of its own: there is no
    /// turn to hang it from, and inventing one would put a turn in the trace
    /// that no person started. It does not count as the session's previous
    /// turn.
    #[must_use]
    pub fn detached(&self) -> TurnTelemetry {
        TurnTelemetry {
            sink: Arc::clone(&self.sink),
            entropy: Arc::clone(&self.entropy),
            clock: Arc::clone(&self.clock),
            session: self.session.clone(),
            turn: None,
            subagent: None,
            detached: true,
            span: SpanPosition {
                context: SpanMint::new(&*self.entropy).root(),
                parent: None,
            },
            trace_state: None,
            previous_turn: None,
            opened: Mutex::new(None),
            finished: AtomicBool::new(false),
            tools: Mutex::new(HashMap::new()),
            reported: Mutex::new(HashMap::new()),
            omitted_rules: Mutex::new(HashSet::new()),
        }
    }
}

/// What a subagent's turns report through: a session of their own, under
/// the tool call in the parent's turn that started them.
///
/// Built by the host that spawns the child, which holds the sink, and handed
/// to the child's run beside its observation.
#[derive(Clone)]
pub struct ChildTelemetry {
    /// The child's own session telemetry.
    pub session: Arc<SessionTelemetry>,
    /// The span of the parent's tool call that started the child.
    pub parent: SpanContext,
}

impl ChildTelemetry {
    /// Reports a child's turns through `sink` as a session of their own,
    /// named `child` when the host knows it, under the parent's `parent` call.
    #[must_use]
    pub fn new(
        sink: Arc<dyn TelemetrySink>,
        entropy: Arc<dyn Entropy>,
        clock: Arc<dyn Clock>,
        child: Option<SessionId>,
        parent: SpanContext,
    ) -> Self {
        let mut session = SessionTelemetry::new(sink, entropy, clock);
        session.session = child;
        Self {
            session: Arc::new(session),
            parent,
        }
    }

    /// The telemetry for one of the child's turns, numbered by `subagent`,
    /// continuing the parent's trace under the spawning tool call.
    #[must_use]
    pub fn turn(&self, subagent: NonZeroU64) -> TurnTelemetry {
        let mut turn = self.session.turn(
            subagent,
            Some(RemoteParent {
                context: self.parent,
                trace_state: None,
            }),
        );
        turn.subagent = Some(subagent);
        turn
    }
}

/// A caller's position in a trace, as it sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteParent {
    /// The caller's span, read from its `traceparent`.
    pub context: SpanContext,
    /// Its `tracestate`, carried on unread.
    pub trace_state: Option<TraceState>,
}

/// What one turn reports, and where its spans sit.
pub struct TurnTelemetry {
    sink: Arc<dyn TelemetrySink>,
    entropy: Arc<dyn Entropy>,
    clock: Arc<dyn Clock>,
    session: Option<SessionId>,
    turn: Option<NonZeroU64>,
    /// The subagent the turn belongs to, when it is a child's.
    subagent: Option<NonZeroU64>,
    /// Whether this belongs to no turn, so each request is a root of its own.
    detached: bool,
    span: SpanPosition,
    trace_state: Option<TraceState>,
    previous_turn: Option<SpanContext>,
    /// When the turn opened, and what it opened under.
    opened: Mutex<Option<Opened>>,
    finished: AtomicBool,
    tools: Mutex<HashMap<ToolCallId, OpenToolCall>>,
    /// Each finished call and its span, so a request it sent that is written
    /// down after it ended still hangs under it.
    reported: Mutex<HashMap<ToolCallId, SpanContext>>,
    /// The instruction files already reported left out this turn, and why.
    omitted_rules: Mutex<HashSet<(String, ContextRuleOmission)>>,
}

/// The value behind `lock`, even when a panic elsewhere poisoned it: a span
/// reported late is better than a turn that cannot report at all.
fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// When a turn opened, and what it opened under, for its ending to repeat.
#[derive(Clone)]
struct Opened {
    at: SystemTime,
    agent_version: Option<String>,
    model_profile: &'static str,
}

/// A tool call that has started and not yet finished.
#[derive(Clone, Copy)]
struct OpenToolCall {
    started_at: SystemTime,
    span: SpanContext,
}

impl TurnTelemetry {
    /// The turn's own span: the parent of everything the turn does, and what a
    /// request it makes names as its parent in `traceparent`.
    #[must_use]
    pub const fn span(&self) -> SpanContext {
        self.span.context
    }

    /// Reports that the turn opened under `definition`, the digest of the
    /// agent definition its prompt came from, and under `profile`, the model
    /// profile of its provider and model. Only the first call counts.
    pub(crate) fn started(&self, definition: Option<ContentHash>, profile: &ModelProfile) {
        let opening = {
            let mut opened = held(&self.opened);
            if self.detached || opened.is_some() {
                return;
            }
            let opening = Opened {
                at: self.clock.now(),
                agent_version: definition.map(|digest| format!("sha256:{digest}")),
                model_profile: profile.id,
            };
            *opened = Some(opening.clone());
            opening
        };
        self.sink.record(TelemetryRecord::TurnStarted(TurnStartedRecord {
            span: self.span,
            scope: self.scope(TraceContext::new()),
            started_at: opening.at,
            trace_state: self.trace_state.clone(),
            previous_turn: self.previous_turn,
            agent_version: opening.agent_version,
            model_profile: Some(opening.model_profile.to_owned()),
        }));
    }

    /// Reports that the turn ended. Only the first call counts, matching
    /// [`crate::finalization::PromptFinishTrace`], whose first ending is the true one.
    pub(crate) fn finished(&self, outcome: PromptOutcome) {
        if self.detached || self.finished.swap(true, Ordering::AcqRel) {
            return;
        }
        let now = self.clock.now();
        let (started_at, agent_version, model_profile) = match held(&self.opened).clone() {
            Some(Opened {
                at,
                agent_version,
                model_profile,
            }) => (at, agent_version, Some(model_profile.to_owned())),
            None => (now, None, None),
        };
        self.sink.record(TelemetryRecord::TurnFinished(TurnFinishedRecord {
            span: self.span,
            scope: self.scope(TraceContext::new()),
            started_at,
            duration: now.duration_since(started_at).unwrap_or_default(),
            outcome: turn_outcome(outcome),
            agent_version,
            model_profile,
        }));
    }

    /// Reports one finished model request.
    pub(crate) fn model_call(&self, call: FinishedModelCall<'_>) {
        let mint = SpanMint::new(&*self.entropy);
        let span = if self.detached {
            SpanPosition {
                context: mint.root(),
                parent: None,
            }
        } else {
            self.child(mint.child_of(&self.span.context))
        };
        self.record_model_call(span, call);
    }

    fn record_model_call(&self, span: SpanPosition, call: FinishedModelCall<'_>) {
        self.sink.record(TelemetryRecord::ModelCall(Box::new(ModelCallRecord {
            span,
            scope: self.scope(call.context),
            started_at: call.started_at,
            duration: call.duration,
            first_output_at: call.first_output_at,
            purpose: span_purpose(call.purpose),
            attempt: call.attempt.get(),
            provider: call.provider.map(str::to_owned),
            requested_model: call.model.to_owned(),
            response_model: None,
            response_id: call.response_id,
            usage: call.usage,
            finish_reason: call.finish_reason.map(str::to_owned),
            failure: call.failure,
        })));
    }

    /// Notes that a tool call started, so its finish can be timed and
    /// parented, and returns the call's span for the work it asks for.
    pub(crate) fn tool_started(&self, call: &ToolCall) -> SpanContext {
        let mint = SpanMint::new(&*self.entropy);
        let open = OpenToolCall {
            started_at: self.clock.now(),
            span: mint.child_of(&self.span.context),
        };
        held(&self.tools).insert(call.id.clone(), open);
        open.span
    }

    /// The span of a tool call that has started and not finished.
    pub(crate) fn tool_span(&self, call: &ToolCallId) -> Option<SpanContext> {
        held(&self.tools).get(call).map(|open| open.span)
    }

    /// Reports that a tool call ended.
    ///
    /// A call that never started, because policy refused it, is reported as
    /// starting and ending now. Only the first ending of a call counts: a
    /// refused call can pass more than one refusal on its way out, and it is
    /// still one call.
    ///
    /// `skill` is the Agent Skill the call loaded, or the resource of one it
    /// read, for a call that used one.
    pub(crate) fn tool_finished(
        &self,
        call: &ToolCall,
        outcome: ToolOutcome,
        skill: Option<&trogonai_harness_types::skill_use::SkillUse>,
        context: TraceContext,
    ) {
        let now = self.clock.now();
        let open = {
            let mut reported = held(&self.reported);
            if reported.contains_key(&call.id) {
                return;
            }
            let open = held(&self.tools).remove(&call.id).unwrap_or_else(|| OpenToolCall {
                started_at: now,
                span: SpanMint::new(&*self.entropy).child_of(&self.span.context),
            });
            reported.insert(call.id.clone(), open.span);
            open
        };
        self.sink.record(TelemetryRecord::ToolCall(ToolCallRecord {
            span: self.child(open.span),
            scope: self.scope(context),
            started_at: open.started_at,
            duration: now.duration_since(open.started_at).unwrap_or_default(),
            tool: call.name.clone(),
            call_id: call.id.clone(),
            kind: tool_kind(call),
            outcome,
            skill: skill.cloned(),
        }));
    }

    /// Reports one HTTP request the tool call `call` sent on the model's
    /// behalf, as a span under that call's whether or not the call has ended.
    ///
    /// A request a model answered and reported usage for, such as a search
    /// worker's, is also a model request: it is reported as one too, beside
    /// the network span, so its tokens count with every other model's. A
    /// search's model is a web-search request; any other is auxiliary.
    pub(crate) fn network_call(&self, call: &ToolCallId, sent: &ToolNetworkCall, context: TraceContext) {
        // One lock at a time: `tool_finished` takes these in the other order.
        let open = held(&self.tools).get(call).map(|open| open.span);
        let parent = open
            .or_else(|| held(&self.reported).get(call).copied())
            .unwrap_or(self.span.context);
        let mint = SpanMint::new(&*self.entropy);
        let under_call = |context: SpanContext| SpanPosition {
            context,
            parent: Some(parent.span_id),
        };
        if let (Some(model), Some(usage)) = (sent.model.as_deref(), sent.usage) {
            self.record_model_call(
                under_call(mint.child_of(&parent)),
                FinishedModelCall {
                    context,
                    purpose: match sent.kind {
                        ToolNetworkCallKind::WebSearch => ModelPurpose::WebSearch,
                        ToolNetworkCallKind::WebFetch => ModelPurpose::Auxiliary,
                    },
                    attempt: NonZeroU32::MIN,
                    provider: None,
                    model,
                    started_at: sent.started_at,
                    duration: sent.duration,
                    first_output_at: None,
                    response_id: None,
                    usage: Some(usage.into()),
                    finish_reason: sent.stop_reason.as_deref(),
                    failure: None,
                },
            );
        }
        self.sink.record(TelemetryRecord::NetworkCall(NetworkCallRecord {
            span: under_call(mint.child_of(&parent)),
            scope: self.scope(context),
            started_at: sent.started_at,
            duration: sent.duration,
            kind: match sent.kind {
                ToolNetworkCallKind::WebSearch => NetworkCallKind::WebSearch,
                ToolNetworkCallKind::WebFetch => NetworkCallKind::WebFetch,
            },
            status: sent.status,
            failure: sent.failure.as_deref().and_then(NetworkCallRecord::failure_name),
        }));
    }

    /// Reports what became of each instruction file a gather looked at, as
    /// events on the turn's span.
    ///
    /// A file left out is reported once a turn: every later step that asks
    /// about the same directory finds it left out again, and repeating that
    /// says nothing new.
    pub(crate) fn context_rules(
        &self,
        reports: &[ContextRuleReport],
        load_reason: ContextRuleLoadReason,
        context: TraceContext,
    ) {
        if self.detached {
            return;
        }
        let at = self.clock.now();
        let scope = self.scope(context);
        let mut omitted = held(&self.omitted_rules);
        for report in reports {
            if let ContextRuleAction::Omitted(reason) = report.action
                && !omitted.insert((report.source.clone(), reason))
            {
                continue;
            }
            self.sink.record(TelemetryRecord::ContextRule(ContextRuleRecord {
                within: self.span.context,
                scope: scope.clone(),
                at,
                path: report.path.clone(),
                rule_scope: report.scope,
                load_reason,
                action: report.action.clone(),
            }));
        }
    }

    const fn child(&self, context: SpanContext) -> SpanPosition {
        SpanPosition {
            context,
            parent: Some(self.span.context.span_id),
        }
    }

    fn scope(&self, context: TraceContext) -> TelemetryScope {
        TelemetryScope {
            session: self.session.clone(),
            turn: self.turn,
            step: context.step(),
            subagent: context.subagent().or(self.subagent),
        }
    }
}

/// One model request that has finished, as the gateway step saw it.
pub(crate) struct FinishedModelCall<'a> {
    pub context: TraceContext,
    pub purpose: ModelPurpose,
    /// Which request of its call this was, as the step that made it counts
    /// them, so the span and the session's call counts number a retry alike.
    pub attempt: NonZeroU32,
    pub provider: Option<&'a str>,
    pub model: &'a str,
    pub started_at: SystemTime,
    pub duration: Duration,
    pub first_output_at: Option<SystemTime>,
    pub response_id: Option<String>,
    pub usage: Option<ProviderUsage>,
    pub finish_reason: Option<&'a str>,
    pub failure: Option<ModelCallFailure>,
}

/// Where a model request sits, carried on the gateway step that makes it.
#[derive(Clone, Copy)]
pub struct ModelCallTelemetry<'a> {
    /// The turn the request belongs to.
    pub turn: &'a TurnTelemetry,
    /// The step and subagent the request belongs to.
    pub context: TraceContext,
    /// The provider the route sends it to.
    pub provider: Option<&'a str>,
}

impl<'a> ModelCallTelemetry<'a> {
    /// The first try of a conversation request in `turn`.
    #[must_use]
    pub const fn agent(turn: &'a TurnTelemetry) -> Self {
        Self {
            turn,
            context: TraceContext::new(),
            provider: None,
        }
    }
}

/// Reports a tool call refused before it ran, when the turn reports anything.
pub(crate) fn record_refused_call(telemetry: Option<&TurnTelemetry>, call: &ToolCall, context: TraceContext) {
    if let Some(telemetry) = telemetry {
        telemetry.tool_finished(call, ToolOutcome::Rejected, None, context);
    }
}

/// How a call that reached its tool ended.
pub(crate) const fn ran_outcome(succeeded: bool) -> ToolOutcome {
    if succeeded {
        ToolOutcome::Succeeded
    } else {
        ToolOutcome::ToolFailed
    }
}

/// How the turn ended, in the few terms a trace viewer filters on.
///
/// Every ending the loop has a name for is a failure unless it is one of the
/// few that are not: the model answering, the work moving to the background or
/// to a steering turn, a person stopping it, or a recovery waiting on them.
const fn turn_outcome(outcome: PromptOutcome) -> TurnOutcome {
    match outcome {
        PromptOutcome::Assistant | PromptOutcome::Background | PromptOutcome::SteeringHandoff => TurnOutcome::Completed,
        PromptOutcome::Cancelled | PromptOutcome::Interrupted => TurnOutcome::Interrupted,
        PromptOutcome::RecoveryPaused => TurnOutcome::Paused,
        _ => TurnOutcome::Failed,
    }
}

const fn span_purpose(purpose: ModelPurpose) -> SpanPurpose {
    match purpose {
        ModelPurpose::Agent => SpanPurpose::Agent,
        ModelPurpose::Compaction => SpanPurpose::Compaction,
        ModelPurpose::Vision => SpanPurpose::Vision,
        ModelPurpose::Title => SpanPurpose::Title,
        ModelPurpose::PermissionReview => SpanPurpose::PermissionReview,
        ModelPurpose::WebSearch => SpanPurpose::WebSearch,
        ModelPurpose::Auxiliary => SpanPurpose::Auxiliary,
    }
}

/// Whether the tool comes from an MCP server.
///
/// The MCP runtime advertises every server tool as `mcp__{server}__{tool}`, so
/// the name alone says where a call goes, at every point a call is reported.
fn tool_kind(call: &ToolCall) -> ToolKind {
    if call.name.as_str().starts_with("mcp__") {
        ToolKind::Mcp
    } else {
        ToolKind::Builtin
    }
}

#[cfg(test)]
mod tests;
