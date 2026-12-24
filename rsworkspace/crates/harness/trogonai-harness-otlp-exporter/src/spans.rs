//! Spans built from records, and the trace request that carries them.

use crate::conventions as names;
use crate::model::{ModelCall, NetworkCall, Scope, SpanContext, SpanPosition, ToolCall, TurnFinished, TurnStarted};
use crate::otlp::{self, Attribute};
use crate::proto::Writer;

/// `Span.SpanKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanKind {
    /// Work inside the process.
    Internal = 1,
    /// A request to another service.
    Client = 3,
}

/// `Status.StatusCode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusCode {
    /// Nothing to say.
    Unset = 0,
    /// The operation failed.
    Error = 2,
}

/// One finished span.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    /// Where it sits.
    pub position: SpanPosition,
    /// The `tracestate` it carries.
    pub trace_state: Option<String>,
    /// Its name.
    pub name: String,
    /// Its kind.
    pub kind: SpanKind,
    /// When it started, in Unix nanoseconds.
    pub start: u64,
    /// When it ended, in Unix nanoseconds.
    pub end: u64,
    /// Its attributes.
    pub attributes: Vec<Attribute>,
    /// The spans it links to.
    pub links: Vec<SpanContext>,
    /// Whether it failed.
    pub status: StatusCode,
}

pub(crate) fn scope_attributes(scope: &Scope, attributes: &mut Vec<Attribute>) {
    if let Some(session) = &scope.session {
        attributes.push(Attribute::str(names::GEN_AI_CONVERSATION_ID, session.clone()));
    }
    if let Some(turn) = scope.turn {
        attributes.push(Attribute::int(names::TROGONAI_TURN_NUMBER, turn));
    }
    if let Some(step) = scope.step {
        attributes.push(Attribute::int(names::TROGONAI_STEP, step));
    }
    if let Some(subagent) = scope.subagent {
        attributes.push(Attribute::int(names::TROGONAI_SUBAGENT, subagent));
    }
}

/// What a turn ran under: `gen_ai.agent.version` when it ran under a served
/// definition, and `trogonai.model_profile.id` when its model profile is known.
fn ran_under(agent_version: Option<&str>, model_profile: Option<&str>) -> impl Iterator<Item = Attribute> {
    let version = agent_version.map(|version| Attribute::str(names::GEN_AI_AGENT_VERSION, version));
    let profile = model_profile.map(|profile| Attribute::str(names::TROGONAI_MODEL_PROFILE_ID, profile));
    version.into_iter().chain(profile)
}

/// The span of a turn that ended, carrying what its opening said.
#[must_use]
pub fn turn(finished: &TurnFinished, opened: Option<&TurnStarted>, agent: &str) -> Span {
    let mut attributes = vec![
        Attribute::str(names::GEN_AI_OPERATION_NAME, names::GEN_AI_OPERATION_NAME_INVOKE_AGENT),
        Attribute::str(names::GEN_AI_AGENT_NAME, agent),
        Attribute::str(names::TROGONAI_TURN_OUTCOME, finished.outcome.as_str()),
    ];
    // The finish carries the version and profile itself, so a turn whose
    // opening was never seen still says what it ran under.
    attributes.extend(ran_under(
        finished.agent_version.as_deref(),
        finished.model_profile.as_deref(),
    ));
    scope_attributes(&finished.scope, &mut attributes);
    let failed = matches!(finished.outcome, crate::model::TurnOutcome::Failed);
    if failed {
        attributes.push(Attribute::str(names::ERROR_TYPE, finished.outcome.as_str()));
    }
    Span {
        position: finished.span,
        trace_state: opened.and_then(|opened| opened.trace_state.clone()),
        name: format!("{} {agent}", names::GEN_AI_OPERATION_NAME_INVOKE_AGENT),
        kind: SpanKind::Internal,
        start: finished.started_at,
        end: finished.started_at.saturating_add(finished.duration),
        attributes,
        links: opened.and_then(|opened| opened.previous_turn).into_iter().collect(),
        status: if failed { StatusCode::Error } else { StatusCode::Unset },
    }
}

/// The span of a turn the process ended before the turn did.
#[must_use]
pub fn abandoned_turn(opened: &TurnStarted, now: u64, agent: &str) -> Span {
    let mut attributes = vec![
        Attribute::str(names::GEN_AI_OPERATION_NAME, names::GEN_AI_OPERATION_NAME_INVOKE_AGENT),
        Attribute::str(names::GEN_AI_AGENT_NAME, agent),
        Attribute::bool(names::TROGONAI_TURN_ABANDONED, true),
    ];
    attributes.extend(ran_under(
        opened.agent_version.as_deref(),
        opened.model_profile.as_deref(),
    ));
    scope_attributes(&opened.scope, &mut attributes);
    Span {
        position: opened.span,
        trace_state: opened.trace_state.clone(),
        name: format!("{} {agent}", names::GEN_AI_OPERATION_NAME_INVOKE_AGENT),
        kind: SpanKind::Internal,
        start: opened.started_at,
        end: now.max(opened.started_at),
        attributes,
        links: opened.previous_turn.into_iter().collect(),
        status: StatusCode::Unset,
    }
}

/// The span of one model request.
#[must_use]
pub fn model_call(call: &ModelCall) -> Span {
    let mut attributes = vec![
        Attribute::str(names::GEN_AI_OPERATION_NAME, names::GEN_AI_OPERATION_NAME_CHAT),
        Attribute::str(names::GEN_AI_REQUEST_MODEL, call.requested_model.clone()),
        Attribute::str(names::TROGONAI_MODEL_PURPOSE, call.purpose.as_str()),
        Attribute::int(names::TROGONAI_ATTEMPT, u64::from(call.attempt)),
    ];
    if let Some(provider) = &call.provider {
        attributes.push(Attribute::str(names::GEN_AI_PROVIDER_NAME, provider.clone()));
    }
    if let Some(model) = &call.response_model {
        attributes.push(Attribute::str(names::GEN_AI_RESPONSE_MODEL, model.clone()));
    }
    if let Some(id) = &call.response_id {
        attributes.push(Attribute::str(names::GEN_AI_RESPONSE_ID, id.clone()));
    }
    if let Some(reason) = &call.finish_reason {
        attributes.push(Attribute::str_list(
            names::GEN_AI_RESPONSE_FINISH_REASONS,
            vec![reason.clone()],
        ));
    }
    if let Some(usage) = &call.usage {
        for (key, count) in [
            (names::GEN_AI_USAGE_INPUT_TOKENS, usage.input),
            (names::GEN_AI_USAGE_OUTPUT_TOKENS, usage.output),
            (names::GEN_AI_USAGE_CACHE_READ_INPUT_TOKENS, usage.cache_read),
            (names::GEN_AI_USAGE_CACHE_CREATION_INPUT_TOKENS, usage.cache_write),
            (names::GEN_AI_USAGE_REASONING_OUTPUT_TOKENS, usage.reasoning),
            (names::TROGONAI_BILLED_USD_MICROS, usage.charged_micros),
        ] {
            if let Some(count) = count {
                attributes.push(Attribute::int(key, count));
            }
        }
    }
    if let Some(failure) = call.failure {
        attributes.push(Attribute::str(names::ERROR_TYPE, failure.as_str()));
    }
    scope_attributes(&call.scope, &mut attributes);
    Span {
        position: call.span,
        trace_state: None,
        name: format!("{} {}", names::GEN_AI_OPERATION_NAME_CHAT, call.requested_model),
        kind: SpanKind::Client,
        start: call.started_at,
        end: call.started_at.saturating_add(call.duration),
        attributes,
        links: Vec::new(),
        status: if call.failure.is_some() {
            StatusCode::Error
        } else {
            StatusCode::Unset
        },
    }
}

/// The span of one tool call.
#[must_use]
pub fn tool_call(call: &ToolCall) -> Span {
    let mut attributes = vec![
        Attribute::str(names::GEN_AI_OPERATION_NAME, names::GEN_AI_OPERATION_NAME_EXECUTE_TOOL),
        Attribute::str(names::GEN_AI_TOOL_NAME, call.tool.clone()),
        Attribute::str(names::GEN_AI_TOOL_CALL_ID, call.call_id.clone()),
        Attribute::str(names::GEN_AI_TOOL_TYPE, call.kind.as_str()),
    ];
    let mut name = format!("{} {}", names::GEN_AI_OPERATION_NAME_EXECUTE_TOOL, call.tool);
    if let Some(skill) = &call.skill {
        // Named for the skill as the conventions' `load_skill` refinement
        // asks, and for a resource read also for the resource, as
        // `read_skill_resource` asks: never for the skill alone.
        attributes.push(Attribute::str(names::GEN_AI_SKILL_NAME, skill.name.clone()));
        name = match &skill.resource {
            Some(resource) => {
                attributes.push(Attribute::str(names::GEN_AI_SKILL_RESOURCE_NAME, resource.clone()));
                format!("{name} {} {resource}", skill.name)
            }
            None => format!("{name} {}", skill.name),
        };
    }
    let error = call.outcome.error_type();
    if let Some(error) = error {
        attributes.push(Attribute::str(names::ERROR_TYPE, error));
    }
    scope_attributes(&call.scope, &mut attributes);
    Span {
        position: call.span,
        trace_state: None,
        name,
        kind: SpanKind::Internal,
        start: call.started_at,
        end: call.started_at.saturating_add(call.duration),
        attributes,
        links: Vec::new(),
        status: if error.is_some() {
            StatusCode::Error
        } else {
            StatusCode::Unset
        },
    }
}

/// The span of one HTTP request a tool sent, a client span under the tool
/// call. Named for what it was for: the method and address are not carried.
pub fn network_call(call: &NetworkCall) -> Span {
    let mut attributes = vec![Attribute::str(names::TROGONAI_NETWORK_KIND, call.kind.as_str())];
    if let Some(status) = call.status {
        attributes.push(Attribute::int(names::HTTP_RESPONSE_STATUS_CODE, u64::from(status)));
    }
    let error = call.error_type();
    if let Some(error) = &error {
        attributes.push(Attribute::str(names::ERROR_TYPE, error.clone()));
    }
    scope_attributes(&call.scope, &mut attributes);
    Span {
        position: call.span,
        trace_state: None,
        name: call.kind.as_str().to_owned(),
        kind: SpanKind::Client,
        start: call.started_at,
        end: call.started_at.saturating_add(call.duration),
        attributes,
        links: Vec::new(),
        status: if error.is_some() {
            StatusCode::Error
        } else {
            StatusCode::Unset
        },
    }
}

/// `Span`: trace_id 1, span_id 2, trace_state 3, parent_span_id 4, name 5,
/// kind 6, start 7, end 8, attributes 9, links 13, status 15,
/// flags 16.
fn span(span: &Span) -> Writer {
    let mut message = Writer::new();
    message.bytes(1, &span.position.context.trace_id);
    message.bytes(2, &span.position.context.span_id);
    if let Some(state) = &span.trace_state {
        message.string(3, state);
    }
    if let Some(parent) = &span.position.parent {
        message.bytes(4, parent);
    }
    message.string(5, &span.name);
    message.varint(6, span.kind as u64);
    message.fixed64(7, span.start);
    message.fixed64(8, span.end);
    otlp::attributes(&mut message, 9, &span.attributes);
    for link in &span.links {
        // `Span.Link`: trace_id 1, span_id 2, flags 6.
        let mut written = Writer::new();
        written.bytes(1, &link.trace_id);
        written.bytes(2, &link.span_id);
        written.fixed32(6, u32::from(link.flags));
        message.message(13, written);
    }
    if span.status != StatusCode::Unset {
        // `Status`: code 3.
        let mut status = Writer::new();
        status.varint(3, span.status as u64);
        message.message(15, status);
    }
    message.fixed32(16, u32::from(span.position.context.flags));
    message
}

/// `ExportTraceServiceRequest` holding `spans` under one resource and scope.
///
/// `ExportTraceServiceRequest`: resource_spans 1. `ResourceSpans`: resource 1,
/// scope_spans 2. `ScopeSpans`: scope 1, spans 2, schema_url 3.
#[must_use]
pub fn request(resource_attributes: &[Attribute], spans: &[Span]) -> Vec<u8> {
    let mut scope_spans = Writer::new();
    scope_spans.message(1, otlp::scope());
    for one in spans {
        scope_spans.message(2, span(one));
    }
    scope_spans.string(3, otlp::schema_url());
    let mut resource_spans = Writer::new();
    resource_spans.message(1, otlp::resource(resource_attributes));
    resource_spans.message(2, scope_spans);
    let mut request = Writer::new();
    request.message(1, resource_spans);
    request.finish()
}
