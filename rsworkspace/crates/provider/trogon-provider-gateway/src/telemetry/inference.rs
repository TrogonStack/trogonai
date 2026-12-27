//! Keep the HTTP exchange, the admitted inference and individual provider
//! attempts separate. Only the private Console socket supplies a trace parent.
#[path = "inference_body.rs"]
mod body;
#[path = "inference_client.rs"]
mod client;
mod constants;
#[path = "inference_model.rs"]
mod model;
#[path = "request_method.rs"]
mod request_method;
#[path = "responses/mod.rs"]
mod responses;
#[path = "inference_signals.rs"]
mod signals;

use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, Version},
    middleware::{self, Next},
    response::Response,
};
use client::Call;
pub use client::{ProviderRequest, begin_responses};
use constants::SCOPE;

/// A worker host can attach a bounded sender to the response to observe the
/// same terminal result as the trace without reading the stream a second time.
#[derive(Clone)]
pub struct WorkerObserver(pub tokio::sync::mpsc::Sender<WorkerCompletion>);

pub struct WorkerCompletion {
    pub trace: opentelemetry::trace::TraceId,
    pub outcome: &'static str,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
}
use opentelemetry::{
    Context, KeyValue, global,
    propagation::TextMapPropagator,
    trace::{FutureExt, SpanKind, Status, TraceContextExt, Tracer},
};
use opentelemetry_sdk::propagation::TraceContextPropagator;
use request_method::RequestMethod;
use responses::Outcome;
use signals::Signals;
use std::{collections::HashMap, sync::Arc, time::Instant};
use trogon_model_access::provider_connection::session_rpc::{InvocationReference, ObserveResponses};
use trogon_semconv::attribute::{self, TROGONAI_RELAY_INVOCATION as INVOCATION, TROGONAI_STREAM_OUTCOME as OUTCOME};
use trogon_semconv::span;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Ingress {
    Console,
    Worker,
    Standalone,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Responses,
    Models,
    Messages,
    CountTokens,
}

impl Ingress {
    pub fn instrument(self, router: Router) -> Router {
        let signals = Arc::new(Signals::new(trogon_telemetry::meter(SCOPE)));
        router.layer(middleware::from_fn_with_state((self, signals), observe))
    }

    fn name(self) -> &'static str {
        match self {
            Self::Console => "console",
            Self::Worker => "worker",
            Self::Standalone => "standalone",
        }
    }

    fn operation(self, path: &str) -> Option<Operation> {
        match (self, path) {
            (Self::Console, "/auth/chatgpt/test") | (Self::Worker | Self::Standalone, "/v1/responses") => {
                Some(Operation::Responses)
            }
            (Self::Console, "/auth/chatgpt/models") | (Self::Worker, "/v1/models") => Some(Operation::Models),
            (Self::Standalone, "/v1/messages") => Some(Operation::Messages),
            (Self::Standalone, "/v1/messages/count_tokens") => Some(Operation::CountTokens),
            _ => None,
        }
    }

    fn parent(self, headers: &HeaderMap) -> Context {
        if self == Self::Console {
            let mut values = headers.get_all("traceparent").iter();
            if let (Some(value), None) = (values.next(), values.next())
                && let Ok(value) = value.to_str()
                && value.len() == 55
                && value.starts_with("00-")
                && value.ends_with("-01")
            {
                let carrier = HashMap::from([("traceparent".to_owned(), value.to_owned())]);
                return TraceContextPropagator::new().extract_with_context(&Context::new(), &carrier);
            }
        }
        Context::new()
    }
}

async fn observe(State((ingress, signals)): State<(Ingress, Arc<Signals>)>, mut req: Request, next: Next) -> Response {
    let Some(op) = ingress.operation(req.uri().path()) else {
        return next.run(req).await;
    };
    let parent = ingress.parent(req.headers());
    // The path is one of the fixed routes above. Never include a query or raw header.
    let method = RequestMethod::from(req.method()).as_str();
    let mut fields = vec![
        KeyValue::new(attribute::HTTP_REQUEST_METHOD, method),
        KeyValue::new(attribute::HTTP_ROUTE, req.uri().path().to_owned()),
        KeyValue::new(attribute::URL_SCHEME, "http"),
    ];
    let version = match req.version() {
        Version::HTTP_10 => Some("1.0"),
        Version::HTTP_11 => Some("1.1"),
        Version::HTTP_2 => Some("2"),
        Version::HTTP_3 => Some("3"),
        _ => None,
    };
    if let Some(version) = version {
        fields.push(KeyValue::new(attribute::NETWORK_PROTOCOL_VERSION, version));
    }
    let name = format!("{method} {}", req.uri().path());
    let record = Record::start(&global::tracer(SCOPE), ingress, op, &parent, name, fields, signals);
    if ingress == Ingress::Standalone && op == Operation::Responses {
        req.extensions_mut().insert(ObserveResponses(begin_responses));
        req.extensions_mut().insert(record.signals.clone());
    }
    // This worker label is advisory only. It cannot set the trace ID, sampling
    // decision, workload identity or grant and never reaches the provider.
    let codex = ingress == Ingress::Worker && op == Operation::Responses && take_codex_label(req.headers_mut());
    if codex {
        record
            .context
            .span()
            .set_attribute(KeyValue::new(attribute::TROGONAI_CLIENT_NAME, "codex"));
    }
    let mut response = next.run(req).with_context(record.context.clone()).await;
    if codex {
        let span = record.context.span();
        let id = span.span_context();
        if id.is_valid()
            && id.is_sampled()
            && let Ok(header) = id.trace_id().to_string().parse()
        {
            response.headers_mut().insert("x-trogonai-trace", header);
        }
    }
    record.observe(response)
}

pub(super) struct BufferedStream {
    parser: responses::Observer,
    signals: Option<Arc<Signals>>,
}

impl BufferedStream {
    pub(super) fn new(request: &Request) -> Self {
        Self {
            parser: responses::Observer::new(200, Some("text/event-stream")),
            signals: request.extensions().get::<Arc<Signals>>().cloned(),
        }
    }

    pub(super) fn push(&mut self, bytes: &[u8]) {
        let context = Context::current();
        let inference = context.get::<Call>().and_then(|call| call.get());
        self.parser.push_with(bytes, |now, previous| {
            if let (Some(inference), Some(signals)) = (inference, &self.signals) {
                inference.chunk(now, previous, signals);
            }
        });
    }

    pub(super) fn finish(self, response: &mut Response, complete: bool) {
        let outcome = if complete {
            self.parser.finish()
        } else {
            let mut interrupted = Outcome::empty("interrupted");
            interrupted.first_chunk = self.parser.first_chunk();
            interrupted
        };
        response.extensions_mut().insert(outcome);
    }
}

fn take_codex_label(headers: &mut HeaderMap) -> bool {
    let mut values = headers.get_all("x-trogonai-client").iter();
    if values.next().is_some_and(|v| v == "codex") && values.next().is_none() {
        headers.remove("x-trogonai-client");
        return true;
    }
    false
}

struct Record {
    context: Context,
    ingress: Ingress,
    op: Operation,
    started: Instant,
    status: Option<StatusCode>,
    fields: Vec<KeyValue>,
    signals: Arc<Signals>,
    worker: Option<WorkerObserver>,
    ended: bool,
}

impl Record {
    fn start<T: Tracer>(
        tracer: &T,
        ingress: Ingress,
        op: Operation,
        parent: &Context,
        name: String,
        fields: Vec<KeyValue>,
        signals: Arc<Signals>,
    ) -> Self
    where
        T::Span: Send + Sync + 'static,
    {
        let started = Instant::now();
        let span = tracer
            .span_builder(name)
            .with_kind(SpanKind::Server)
            .with_attributes(fields.clone())
            .start_with_context(tracer, parent);
        let mut context = Context::new().with_span(span).with_value(op);
        if op == Operation::Responses {
            context = context.with_value(Call::default());
        }
        context
            .span()
            .set_attribute(KeyValue::new(attribute::TROGONAI_CALLER, ingress.name()));
        Self {
            context,
            ingress,
            op,
            started,
            status: None,
            fields,
            signals,
            worker: None,
            ended: false,
        }
    }

    fn observe(mut self, mut response: Response) -> Response {
        if self.ingress == Ingress::Worker {
            self.worker = response.extensions_mut().remove::<WorkerObserver>();
        }
        let status = response.status();
        self.status = Some(status);
        self.fields.push(KeyValue::new(
            attribute::HTTP_RESPONSE_STATUS_CODE,
            i64::from(status.as_u16()),
        ));
        self.context.span().set_attribute(KeyValue::new(
            attribute::HTTP_RESPONSE_STATUS_CODE,
            i64::from(status.as_u16()),
        ));
        if let Some(reference) = response.extensions().get::<InvocationReference>() {
            self.context
                .span()
                .set_attribute(KeyValue::new(INVOCATION, reference.to_hex()));
        }
        let headers = response.headers();
        if headers.contains_key("trogon-relay-rejected-status") {
            self.finish("rejected");
            return response;
        }
        let provider = headers.get("x-trogonai-upstream").is_some_and(|h| h == "1");
        if provider {
            self.context
                .span()
                .set_attribute(KeyValue::new(attribute::TROGONAI_GATEWAY, "llm-gateway"));
        }
        // Receipt requests consume the upstream stream before the HTTP status
        // is known. Never feed the resulting evidence JSON to the stream parser.
        if let Some(outcome) = response.extensions_mut().remove::<Outcome>() {
            self.parsed(outcome);
            return response;
        }
        let headers = response.headers();
        let parser = if self.op == Operation::Responses && provider && !headers.contains_key("x-trogonai-recovery") {
            let content_type = headers
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|h| h.to_str().ok());
            Some(responses::Observer::new(status.as_u16(), content_type))
        } else {
            None
        };
        let fallback = match status.as_u16() {
            200..=299 if self.op == Operation::Responses => "incomplete",
            200..=299 => "completed",
            401 => "unauthorized",
            403 => "denied",
            409 if self.ingress == Ingress::Worker => "duplicate",
            409 => "reconnect",
            429 => "rate_limited",
            400..=499 => "invalid",
            _ => "unavailable",
        };
        response.map(|body| body::observe(body, self, parser, fallback))
    }

    fn parsed(mut self, outcome: Outcome) {
        self.close(outcome, None);
    }

    fn finish(self, result: &'static str) {
        self.parsed(Outcome::empty(result));
    }

    fn close(&mut self, outcome: Outcome, transport: Option<&'static str>) {
        self.ended = true;
        if let Some(inference) = self.context.get::<Call>().and_then(|call| call.get()) {
            inference.finish(&outcome, &self.signals);
        }
        let span = self.context.span();
        if let Some(worker) = self.worker.take()
            && span.span_context().is_valid()
            && span.span_context().is_sampled()
        {
            // Diagnostics must never stall token delivery or credential release.
            let _ = worker.0.try_send(WorkerCompletion {
                trace: span.span_context().trace_id(),
                outcome: outcome.result,
                input_tokens: outcome.input_tokens,
                output_tokens: outcome.output_tokens,
            });
        }
        if let Some(output) = outcome.output {
            span.set_attribute(KeyValue::new(attribute::TROGONAI_STREAM_OUTPUT_KIND, output));
        }
        let error = self
            .status
            .filter(StatusCode::is_server_error)
            .map(|s| s.as_str().to_owned())
            .or_else(|| transport.map(str::to_owned));
        if let Some(error) = error {
            let field = KeyValue::new(attribute::ERROR_TYPE, error.clone());
            span.set_attribute(field.clone());
            self.fields.push(field);
            span.set_status(Status::error(error));
        }
        span.set_attribute(KeyValue::new(OUTCOME, outcome.result));
        self.signals
            .http
            .record(self.started.elapsed().as_secs_f64(), &self.fields);
        self.signals.log(&self.context, outcome.result);
        span.end();
    }
}

impl Drop for Record {
    fn drop(&mut self) {
        if !self.ended {
            self.close(Outcome::empty("cancelled"), Some("cancelled"));
        }
    }
}

fn finish(context: &Context, result: &'static str, success: bool) {
    let span = context.span();
    span.set_attribute(KeyValue::new(OUTCOME, result));
    if !success {
        span.set_attribute(KeyValue::new(attribute::ERROR_TYPE, result));
        span.set_status(Status::error(result));
    }
    span.end();
}

#[derive(Clone, Copy)]
pub enum Stage {
    Authenticate,
    Authorize,
    Connection,
    Grant,
    Dispatch,
    Acquire,
}

impl Stage {
    pub fn start(self) -> StageSpan {
        let parent = Context::current();
        if matches!(self, Self::Dispatch)
            && let Some(inference) = parent.get::<Call>().and_then(|call| call.get())
        {
            return self.under(&inference.context);
        }
        self.under(&parent)
    }

    pub fn under(self, parent: &Context) -> StageSpan {
        if !parent.span().is_recording() || parent.get::<Operation>().is_none() {
            return StageSpan(None);
        }
        let (name, kind) = match self {
            Self::Authenticate => (span::AUTHENTICATE_REQUEST, SpanKind::Internal),
            Self::Authorize => (span::AUTHORIZE_REQUEST, SpanKind::Internal),
            Self::Connection => (span::AUTHORIZE_CONNECTION, SpanKind::Internal),
            Self::Grant => (span::CHECK_GRANT, SpanKind::Internal),
            Self::Dispatch => (span::DISPATCH_REQUEST, SpanKind::Internal),
            Self::Acquire => (span::ACQUIRE_CREDENTIAL, SpanKind::Client),
        };
        let tracer = global::tracer(SCOPE);
        let span = tracer
            .span_builder(name)
            .with_kind(kind)
            .start_with_context(&tracer, parent);
        StageSpan(Some(parent.with_span(span)))
    }
}

#[must_use]
pub struct StageSpan(Option<Context>);

impl StageSpan {
    pub fn context(&self) -> Context {
        self.0.clone().unwrap_or_default()
    }

    pub fn complete(mut self, success: bool) {
        if let Some(context) = self.0.take() {
            finish(&context, if success { "succeeded" } else { "failed" }, success);
        }
    }

    pub async fn check<T, E>(self, work: impl Future<Output = Result<T, E>>) -> Result<T, E> {
        let result = work.await;
        self.complete(result.is_ok());
        result
    }

    pub fn invocation(self, invocation: Uuid, primary: bool) -> Self {
        if let Some(context) = &self.0 {
            // Same shortened reference as the ledger's InvocationClaimed.
            let reference = InvocationReference::from_invocation(invocation).to_hex();
            let attribute = KeyValue::new(INVOCATION, reference);
            if primary {
                Context::current().span().set_attribute(attribute.clone());
            }
            context.span().set_attribute(attribute);
        }
        self
    }
}

impl Drop for StageSpan {
    fn drop(&mut self) {
        if let Some(context) = self.0.take() {
            finish(&context, "cancelled", false);
        }
    }
}

#[cfg(test)]
#[path = "inference_tests.rs"]
mod tests;
