//! The component boundary: WIT records in, OTLP requests out over `wasi:http`.
//!
//! The guest only asks. The host decides which origins it may reach, and has
//! granted `POST` to the configured endpoints and nothing else.

use std::cell::RefCell;
use std::pin::pin;
use std::time::Duration;

use futures_util::future::{Either, join, join3, select};

use crate::constants;
use crate::exporter::{Config, Endpoint, Exporter, Outgoing};
use crate::model;
use crate::proto::rejected_count;
use crate::retry::{self, Answer};

#[allow(unsafe_code, reason = "wit-bindgen generates the component's export glue")]
mod bindings;

use bindings::Component;
use bindings::exports::trogonstack::trogonai_telemetry::exporter::Guest;
use bindings::trogonstack::trogonai_telemetry::types as wit;
use bindings::wasi::clocks::{monotonic_clock, system_clock};
use bindings::wasi::http::client;
use bindings::wasi::http::types::{ErrorCode, Fields, Method, Request, Response, Scheme};
use bindings::wasi::random::random;

thread_local! {
    /// The exporter, from `configure` until `shutdown`. The host serializes
    /// calls, and each call takes what it needs before it awaits anything.
    static STATE: RefCell<Option<Exporter>> = const { RefCell::new(None) };
}

impl Guest for Component {
    fn configure(config: wit::ExporterConfig) -> Result<(), wit::ConfigError> {
        let config = config_in(config)?;
        STATE.with(|state| {
            let mut state = state.borrow_mut();
            if let Some(exporter) = state.as_mut() {
                exporter.reconfigure(config);
            } else {
                *state = Some(Exporter::new(config, unix_nanos()));
            }
        });
        Ok(())
    }

    async fn send(batch: Vec<wit::TelemetryRecord>) -> Result<wit::ExportReport, wit::ExportError> {
        let records = batch.into_iter().map(record_in).collect();
        let (config, outgoing) = STATE.with(|state| {
            let mut state = state.borrow_mut();
            let exporter = state.as_mut().ok_or(wit::ExportError::NotConfigured)?;
            let outgoing = exporter.take(records, unix_nanos());
            Ok::<_, wit::ExportError>((exporter.config().clone(), outgoing))
        })?;
        let (report, failure, metrics_accepted) = deliver(&config, outgoing).await;
        if metrics_accepted {
            STATE.with(|state| {
                if let Some(exporter) = state.borrow_mut().as_mut() {
                    exporter.metrics_accepted();
                }
            });
        }
        failure.map_or(Ok(report), Err)
    }

    async fn shutdown() -> Result<wit::ExportReport, wit::ExportError> {
        let taken = STATE.with(|state| state.borrow_mut().take());
        let mut exporter = taken.ok_or(wit::ExportError::NotConfigured)?;
        let outgoing = exporter.close(unix_nanos());
        let (report, failure, _) = deliver(exporter.config(), outgoing).await;
        failure.map_or(Ok(report), Err)
    }
}

fn unix_nanos() -> u64 {
    let now = system_clock::now();
    let seconds = u64::try_from(now.seconds).unwrap_or(0);
    seconds
        .saturating_mul(1_000_000_000)
        .saturating_add(u64::from(now.nanoseconds))
}

/// Sends everything `outgoing` holds, trying every request even after one
/// fails. Returns what was sent, the first failure if there was one, and
/// whether the collector accepted the metrics.
///
/// Each signal goes out at the same time as the others, under the one
/// deadline, so an endpoint that hangs costs only its own signal: a stalled
/// `/v1/traces` no longer uses up the time the logs and metrics needed.
async fn deliver(config: &Config, outgoing: Outgoing) -> (wit::ExportReport, Option<wit::ExportError>, bool) {
    let deadline = monotonic_clock::now().saturating_add(u64::from(config.timeout_millis).saturating_mul(1_000_000));
    let headers = config.headers.as_slice();
    let metrics_endpoint = config.metrics_endpoint.as_ref().filter(|_| outgoing.metrics.is_some());
    let (traces, logs, metrics) = join3(
        post_all(config.traces_endpoint.as_ref(), headers, outgoing.traces, deadline),
        post_all(config.logs_endpoint.as_ref(), headers, outgoing.logs, deadline),
        post_all(
            metrics_endpoint,
            headers,
            outgoing.metrics.into_iter().collect(),
            deadline,
        ),
    )
    .await;
    let metrics_accepted = metrics_endpoint.is_some() && metrics.failure.is_none();
    let report = wit::ExportReport {
        spans_sent: traces.sent,
        spans_rejected: traces.rejected,
        data_points_sent: metrics.sent,
        data_points_rejected: metrics.rejected,
        log_records_sent: logs.sent,
        log_records_rejected: logs.rejected,
        retries: traces
            .retries
            .saturating_add(logs.retries)
            .saturating_add(metrics.retries),
    };
    // The first failure taking traces, then logs, then metrics, so the
    // error a caller sees does not depend on which endpoint answered first.
    let failure = traces.failure.or(logs.failure).or(metrics.failure);
    (report, failure, metrics_accepted)
}

/// What one signal's requests came to.
#[derive(Default)]
struct Delivered {
    /// Items in the requests the collector accepted.
    sent: u32,
    /// Items the collector said it rejected from those requests.
    rejected: u64,
    retries: u32,
    failure: Option<wit::ExportError>,
}

/// Posts each body in turn, trying every one even after one fails. A signal
/// with no endpoint sends nothing.
async fn post_all(
    endpoint: Option<&Endpoint>,
    headers: &[(String, String)],
    bodies: Vec<(Vec<u8>, u32)>,
    deadline: u64,
) -> Delivered {
    let mut delivered = Delivered::default();
    let Some(endpoint) = endpoint else {
        return delivered;
    };
    for (body, items) in bodies {
        match post(endpoint, headers, body, deadline).await {
            Ok(posted) => {
                delivered.sent = delivered.sent.saturating_add(items);
                delivered.rejected = delivered.rejected.saturating_add(posted.rejected);
                delivered.retries = delivered.retries.saturating_add(posted.retries);
            }
            Err(error) => {
                delivered.failure.get_or_insert(error);
            }
        }
    }
    delivered
}

/// What one request came to once the collector accepted it.
struct Posted {
    rejected: u64,
    retries: u32,
}

/// One OTLP answer, as far as the retry decision needs it.
struct Answered {
    status: u16,
    retry_after: Option<Duration>,
    body: Vec<u8>,
}

/// Posts `body` until it is accepted, refused for good, or the deadline passes.
async fn post(
    endpoint: &Endpoint,
    headers: &[(String, String)],
    body: Vec<u8>,
    deadline: u64,
) -> Result<Posted, wit::ExportError> {
    let mut retries = 0u32;
    loop {
        let attempt = pin!(send_once(endpoint, headers, body.clone()));
        let expiry = pin!(monotonic_clock::wait_until(deadline));
        let answered = match select(attempt, expiry).await {
            Either::Left((answered, _)) => answered,
            Either::Right(((), _)) => return Err(wit::ExportError::TimedOut),
        };
        let wait = match answered {
            Ok(answered) => match retry::classify(answered.status) {
                Answer::Accepted => {
                    return Ok(Posted {
                        rejected: rejected_count(&answered.body),
                        retries,
                    });
                }
                Answer::Final => return Err(wit::ExportError::Rejected(answered.status)),
                Answer::Retryable => answered
                    .retry_after
                    .unwrap_or_else(|| retry::backoff(retries, random::get_random_u64())),
            },
            Err(ErrorCode::HttpRequestDenied) => return Err(wit::ExportError::Denied),
            Err(error) => {
                let delay = retry::backoff(retries, random::get_random_u64());
                if monotonic_clock::now().saturating_add(nanos(delay)) >= deadline {
                    return Err(wit::ExportError::Transport(format!("{error:?}")));
                }
                delay
            }
        };
        // A wait the deadline would cut short is not worth starting: the
        // request could not be sent again in time.
        if monotonic_clock::now().saturating_add(nanos(wait)) >= deadline {
            return Err(wit::ExportError::TimedOut);
        }
        monotonic_clock::wait_for(nanos(wait)).await;
        retries = retries.saturating_add(1);
    }
}

fn nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// One exchange: the request out, the status, `Retry-After` and body back.
async fn send_once(endpoint: &Endpoint, headers: &[(String, String)], body: Vec<u8>) -> Result<Answered, ErrorCode> {
    let mut fields = vec![
        ("content-type".to_owned(), b"application/x-protobuf".to_vec()),
        ("user-agent".to_owned(), b"trogonai-otlp-exporter".to_vec()),
        // The size is known, so the body goes out with a length rather than
        // chunked, which every collector and proxy reads the same way.
        ("content-length".to_owned(), body.len().to_string().into_bytes()),
    ];
    fields.extend(
        headers
            .iter()
            .filter(|(name, _)| {
                !name.eq_ignore_ascii_case("content-type") && !name.eq_ignore_ascii_case("content-length")
            })
            .map(|(name, value)| (name.clone(), value.as_bytes().to_vec())),
    );
    let fields = Fields::from_list(&fields).map_err(|error| ErrorCode::InternalError(Some(format!("{error:?}"))))?;
    let (mut writer, reader) = bindings::wit_stream::new::<u8>();
    let (_trailers_writer, trailers) = bindings::wit_future::new(|| Ok(None));
    let (request, transmitted) = Request::new(fields, Some(reader), trailers, None);
    let malformed = |()| ErrorCode::InternalError(Some("malformed request".to_owned()));
    request.set_method(&Method::Post).map_err(malformed)?;
    request
        .set_scheme(Some(&if endpoint.secure { Scheme::Https } else { Scheme::Http }))
        .map_err(malformed)?;
    request.set_authority(Some(&endpoint.authority)).map_err(malformed)?;
    request.set_path_with_query(Some(&endpoint.path)).map_err(malformed)?;

    // The transmission verdict is raced against the response rather than
    // awaited first: the host settles it only once the exchange is done.
    let send = pin!(client::send(request));
    let transmitted = pin!(transmitted.into_future());
    let ((response, verdict), _remaining) = join(
        async move {
            match select(send, transmitted).await {
                Either::Left((response, _)) => (response, Ok(())),
                Either::Right((verdict, send)) => (send.await, verdict),
            }
        },
        async move {
            let remaining = writer.write_all(body).await;
            drop(writer);
            remaining
        },
    )
    .await;
    verdict?;
    let response = response?;

    let status = response.get_status_code();
    let response_headers = response.get_headers();
    let retry_after = response_headers
        .get("retry-after")
        .into_iter()
        .next()
        .and_then(|value| retry::retry_after(&String::from_utf8_lossy(&value)));
    drop(response_headers);
    let (_completion_writer, completion) = bindings::wit_future::new(|| Ok(()));
    let (mut stream, response_trailers) = Response::consume_body(response, completion);
    let mut read = Vec::new();
    let mut complete = false;
    while read.len() <= constants::MAX_RESPONSE_BYTES {
        let (result, chunk) = stream.read(Vec::with_capacity(4096)).await;
        read.extend_from_slice(&chunk);
        if matches!(result, wit_bindgen::StreamResult::Dropped) {
            complete = true;
            break;
        }
    }
    drop(stream);
    if complete {
        // A body that ended badly still carried the status that decides
        // what happens next; its trailers have nothing the exporter needs.
        let _ = response_trailers.await;
    }
    read.truncate(constants::MAX_RESPONSE_BYTES);
    Ok(Answered {
        status,
        retry_after,
        body: read,
    })
}

fn config_in(config: wit::ExporterConfig) -> Result<Config, wit::ConfigError> {
    let endpoint = |url: Option<String>| {
        url.map(|url| Endpoint::parse(&url).map_err(wit::ConfigError::InvalidEndpoint))
            .transpose()
    };
    for (name, value) in &config.headers {
        let token = !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte));
        if !token || value.bytes().any(|byte| matches!(byte, b'\r' | b'\n' | 0)) {
            return Err(wit::ConfigError::InvalidHeader(name.clone()));
        }
    }
    Ok(Config {
        traces_endpoint: endpoint(config.traces_endpoint)?,
        metrics_endpoint: endpoint(config.metrics_endpoint)?,
        logs_endpoint: endpoint(config.logs_endpoint)?,
        headers: config.headers,
        timeout_millis: config.timeout_millis.max(1),
        resource: config
            .resource_attributes
            .into_iter()
            .map(|attribute| (attribute.key, attribute.value))
            .collect(),
        agent_name: config.agent_name,
    })
}

fn context_in(context: wit::SpanContext) -> model::SpanContext {
    let mut trace_id = [0; 16];
    trace_id[..8].copy_from_slice(&context.trace_id_high.to_be_bytes());
    trace_id[8..].copy_from_slice(&context.trace_id_low.to_be_bytes());
    model::SpanContext {
        trace_id,
        span_id: context.span_id.to_be_bytes(),
        flags: context.trace_flags,
    }
}

fn position_in(position: wit::SpanPosition) -> model::SpanPosition {
    model::SpanPosition {
        context: context_in(position.context),
        parent: position.parent.map(u64::to_be_bytes),
    }
}

fn scope_in(scope: wit::Scope) -> model::Scope {
    model::Scope {
        session: scope.session,
        turn: scope.turn,
        step: scope.step,
        subagent: scope.subagent,
    }
}

const fn outcome_in(outcome: wit::TurnOutcome) -> model::TurnOutcome {
    match outcome {
        wit::TurnOutcome::Completed => model::TurnOutcome::Completed,
        wit::TurnOutcome::Interrupted => model::TurnOutcome::Interrupted,
        wit::TurnOutcome::Failed => model::TurnOutcome::Failed,
        wit::TurnOutcome::Paused => model::TurnOutcome::Paused,
    }
}

const fn purpose_in(purpose: wit::ModelPurpose) -> model::ModelPurpose {
    match purpose {
        wit::ModelPurpose::Agent => model::ModelPurpose::Agent,
        wit::ModelPurpose::Compaction => model::ModelPurpose::Compaction,
        wit::ModelPurpose::Vision => model::ModelPurpose::Vision,
        wit::ModelPurpose::Title => model::ModelPurpose::Title,
        wit::ModelPurpose::PermissionReview => model::ModelPurpose::PermissionReview,
        wit::ModelPurpose::WebSearch => model::ModelPurpose::WebSearch,
        wit::ModelPurpose::Auxiliary => model::ModelPurpose::Auxiliary,
    }
}

const fn failure_in(failure: wit::ModelCallFailure) -> model::ModelCallFailure {
    match failure {
        wit::ModelCallFailure::QuotaExhausted => model::ModelCallFailure::QuotaExhausted,
        wit::ModelCallFailure::Unauthorized => model::ModelCallFailure::Unauthorized,
        wit::ModelCallFailure::RateLimited => model::ModelCallFailure::RateLimited,
        wit::ModelCallFailure::BadRequest => model::ModelCallFailure::BadRequest,
        wit::ModelCallFailure::Upstream => model::ModelCallFailure::Upstream,
        wit::ModelCallFailure::Transport => model::ModelCallFailure::Transport,
        wit::ModelCallFailure::Malformed => model::ModelCallFailure::Malformed,
        wit::ModelCallFailure::Cancelled => model::ModelCallFailure::Cancelled,
    }
}

const fn kind_in(kind: wit::ToolKind) -> model::ToolKind {
    match kind {
        wit::ToolKind::Builtin => model::ToolKind::Builtin,
        wit::ToolKind::Mcp => model::ToolKind::Mcp,
    }
}

const fn tool_outcome_in(outcome: wit::ToolOutcome) -> model::ToolOutcome {
    match outcome {
        wit::ToolOutcome::Succeeded => model::ToolOutcome::Succeeded,
        wit::ToolOutcome::Rejected => model::ToolOutcome::Rejected,
        wit::ToolOutcome::CommandFailed => model::ToolOutcome::CommandFailed,
        wit::ToolOutcome::ToolFailed => model::ToolOutcome::ToolFailed,
        wit::ToolOutcome::RuntimeFailed => model::ToolOutcome::RuntimeFailed,
    }
}

const fn network_kind_in(kind: wit::NetworkCallKind) -> model::NetworkCallKind {
    match kind {
        wit::NetworkCallKind::WebSearch => model::NetworkCallKind::WebSearch,
        wit::NetworkCallKind::WebFetch => model::NetworkCallKind::WebFetch,
    }
}

fn record_in(record: wit::TelemetryRecord) -> model::Record {
    match record {
        wit::TelemetryRecord::TurnStarted(started) => model::Record::TurnStarted(model::TurnStarted {
            span: position_in(started.span),
            scope: scope_in(started.scope),
            started_at: started.started_at,
            trace_state: started.trace_state,
            previous_turn: started.previous_turn.map(context_in),
            agent_version: started.agent_version,
            model_profile: started.model_profile,
        }),
        wit::TelemetryRecord::TurnFinished(finished) => model::Record::TurnFinished(model::TurnFinished {
            span: position_in(finished.span),
            scope: scope_in(finished.scope),
            started_at: finished.started_at,
            duration: finished.duration_nanos,
            outcome: outcome_in(finished.outcome),
            agent_version: finished.agent_version,
            model_profile: finished.model_profile,
        }),
        wit::TelemetryRecord::ModelCall(call) => model::Record::ModelCall(model::ModelCall {
            span: position_in(call.span),
            scope: scope_in(call.scope),
            started_at: call.started_at,
            duration: call.duration_nanos,
            first_output_at: call.first_output_at,
            purpose: purpose_in(call.purpose),
            attempt: call.attempt,
            provider: call.provider,
            requested_model: call.requested_model,
            response_model: call.response_model,
            response_id: call.response_id,
            usage: call.usage.map(|usage| model::TokenUsage {
                input: usage.input,
                output: usage.output,
                cache_read: usage.cache_read,
                cache_write: usage.cache_write,
                reasoning: usage.reasoning,
                charged_micros: usage.charged_micros,
            }),
            finish_reason: call.finish_reason,
            failure: call.failure.map(failure_in),
        }),
        wit::TelemetryRecord::ToolCall(call) => model::Record::ToolCall(model::ToolCall {
            span: position_in(call.span),
            scope: scope_in(call.scope),
            started_at: call.started_at,
            duration: call.duration_nanos,
            tool: call.tool,
            call_id: call.call_id,
            kind: kind_in(call.kind),
            outcome: tool_outcome_in(call.outcome),
            skill: call.skill.map(|skill| model::SkillUse {
                name: skill.name,
                resource: skill.resource,
            }),
        }),
        wit::TelemetryRecord::NetworkCall(call) => model::Record::NetworkCall(model::NetworkCall {
            span: position_in(call.span),
            scope: scope_in(call.scope),
            started_at: call.started_at,
            duration: call.duration_nanos,
            kind: network_kind_in(call.kind),
            status: call.status,
            failure: call.failure,
        }),
        wit::TelemetryRecord::ContextRule(rule) => model::Record::ContextRule(context_rule_in(rule)),
    }
}

fn context_rule_in(rule: wit::ContextRule) -> model::ContextRule {
    use crate::conventions as names;
    let shown = |bytes, observed_bytes, revision| (Some(bytes), observed_bytes, Some(revision));
    let (action, omission_reason, (bytes, observed_bytes, revision)) = match rule.action {
        wit::ContextRuleAction::Loaded(loaded) => (
            names::TROGONAI_CONTEXT_RULE_ACTION_LOADED,
            None,
            shown(loaded.bytes, None, loaded.revision),
        ),
        wit::ContextRuleAction::Truncated(cut) => (
            names::TROGONAI_CONTEXT_RULE_ACTION_TRUNCATED,
            None,
            shown(cut.bytes, Some(cut.observed_bytes), cut.revision),
        ),
        wit::ContextRuleAction::Omitted(reason) => (
            names::TROGONAI_CONTEXT_RULE_ACTION_OMITTED,
            Some(match reason {
                wit::ContextRuleOmission::HomeUnavailable => {
                    names::TROGONAI_CONTEXT_RULE_OMISSION_REASON_HOME_UNAVAILABLE
                }
                wit::ContextRuleOmission::HomeOutsideWorkspace => {
                    names::TROGONAI_CONTEXT_RULE_OMISSION_REASON_HOME_OUTSIDE_WORKSPACE
                }
                wit::ContextRuleOmission::UnsafeTarget => names::TROGONAI_CONTEXT_RULE_OMISSION_REASON_UNSAFE_TARGET,
                wit::ContextRuleOmission::Unreadable => names::TROGONAI_CONTEXT_RULE_OMISSION_REASON_UNREADABLE,
                wit::ContextRuleOmission::Oversized => names::TROGONAI_CONTEXT_RULE_OMISSION_REASON_OVERSIZED,
                wit::ContextRuleOmission::NonRegular => names::TROGONAI_CONTEXT_RULE_OMISSION_REASON_NON_REGULAR,
                wit::ContextRuleOmission::Symlink => names::TROGONAI_CONTEXT_RULE_OMISSION_REASON_SYMLINK,
                wit::ContextRuleOmission::SelectionCap => names::TROGONAI_CONTEXT_RULE_OMISSION_REASON_SELECTION_CAP,
                wit::ContextRuleOmission::TotalLimit => names::TROGONAI_CONTEXT_RULE_OMISSION_REASON_TOTAL_LIMIT,
            }),
            (None, None, None),
        ),
    };
    model::ContextRule {
        within: context_in(rule.within),
        scope: scope_in(rule.scope),
        at: rule.at,
        path: rule.path,
        rule_scope: rule.rule_scope.map(|scope| match scope {
            wit::ContextRuleScope::Global => names::TROGONAI_CONTEXT_RULE_SCOPE_GLOBAL,
            wit::ContextRuleScope::Ancestor => names::TROGONAI_CONTEXT_RULE_SCOPE_ANCESTOR,
            wit::ContextRuleScope::Workspace => names::TROGONAI_CONTEXT_RULE_SCOPE_WORKSPACE,
            wit::ContextRuleScope::Subtree => names::TROGONAI_CONTEXT_RULE_SCOPE_SUBTREE,
        }),
        load_reason: match rule.load_reason {
            wit::ContextRuleLoadReason::TurnStart => names::TROGONAI_CONTEXT_RULE_LOAD_REASON_TURN_START,
            wit::ContextRuleLoadReason::ToolTarget => names::TROGONAI_CONTEXT_RULE_LOAD_REASON_TOOL_TARGET,
        },
        action,
        omission_reason,
        bytes,
        observed_bytes,
        revision,
    }
}
