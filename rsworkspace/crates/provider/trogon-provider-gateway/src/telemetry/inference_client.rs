use super::{OUTCOME, Operation, SCOPE, responses::Outcome, signals::Signals};
use opentelemetry::{
    Context, KeyValue, global,
    trace::{SpanKind, Status, TraceContextExt, Tracer},
};
use std::{
    sync::{Arc, OnceLock},
    time::Instant,
};
use trogon_semconv::{attribute, span};

// A syntactically valid model can still contain an account or deployment name.
// Unknown names keep working, but are omitted from telemetry.
pub(super) fn safe_model(name: &str) -> Option<&'static str> {
    const PUBLIC_MODELS: &[&str] = &[
        "gpt-6",
        "gpt-6.3-astra",
        "gpt-6.2-astra",
        "gpt-5.5",
        "gpt-5.4",
        "gpt-5.3-codex",
        "gpt-5.2-codex",
        "gpt-4.1",
        "gpt-4.1-2025-04-14",
    ];
    PUBLIC_MODELS.iter().copied().find(|&model| model == name)
}

pub(super) type Call = Arc<OnceLock<Inference>>;

pub(super) struct Inference {
    pub context: Context,
    started: Instant,
    dimensions: Vec<KeyValue>,
}

/// Called only on the admitted streaming Responses path. Rechecking credentials
/// or retrying a model listing must never create a second inference.
pub fn begin_responses(model: &str) {
    let parent = Context::current();
    if let Some(call) = parent.get::<Call>() {
        call.get_or_init(|| Inference::start(&global::tracer(SCOPE), &parent, model));
    }
}

impl Inference {
    pub(super) fn start<T: Tracer>(tracer: &T, parent: &Context, model: &str) -> Self
    where
        T::Span: Send + Sync + 'static,
    {
        let started = Instant::now();
        let model = safe_model(model);
        let name = model.map_or_else(|| span::CHAT.to_owned(), |name| format!("{} {name}", span::CHAT));
        let dimensions = Self::dimensions(model);
        let mut attributes = dimensions.clone();
        attributes.push(KeyValue::new(attribute::OPENAI_API_TYPE, "responses"));
        attributes.push(KeyValue::new(attribute::GEN_AI_REQUEST_STREAM, true));
        let span = tracer
            .span_builder(name)
            .with_kind(SpanKind::Client)
            .with_attributes(attributes)
            .start_with_context(tracer, parent);
        // Do not retain the parent context: it owns this call.
        Self {
            context: Context::new().with_span(span).with_value(Operation::Responses),
            started,
            dimensions,
        }
    }

    fn dimensions(model: Option<&'static str>) -> Vec<KeyValue> {
        let mut fields = vec![
            KeyValue::new(attribute::GEN_AI_OPERATION_NAME, span::CHAT),
            KeyValue::new(attribute::GEN_AI_PROVIDER_NAME, "openai"),
        ];
        if let Some(model) = model {
            fields.push(KeyValue::new(attribute::GEN_AI_REQUEST_MODEL, model));
        }
        fields
    }

    pub(super) fn chunk(&self, now: Instant, previous: Option<Instant>, signals: &Signals) {
        let (histogram, from) = match previous {
            None => (&signals.first_chunk, self.started),
            Some(last) => (&signals.output_chunk, last),
        };
        histogram.record(now.duration_since(from).as_secs_f64(), &self.dimensions);
    }

    pub(super) fn finish(&self, outcome: &Outcome, signals: &Signals) {
        let mut dimensions = self.dimensions.clone();
        let span = self.context.span();
        if let Some(model) = outcome.response_model {
            let field = KeyValue::new(attribute::GEN_AI_RESPONSE_MODEL, model);
            span.set_attribute(field.clone());
            dimensions.push(field);
        }
        if let Some(output) = outcome.output {
            span.set_attribute(KeyValue::new(attribute::TROGONAI_STREAM_OUTPUT_KIND, output));
        }
        if outcome.result != "completed" {
            let error = KeyValue::new(attribute::ERROR_TYPE, outcome.result);
            span.set_status(Status::error(outcome.result));
            span.set_attribute(error.clone());
            dimensions.push(error);
        }
        if let Some(first) = outcome
            .first_chunk
            .and_then(|at| at.checked_duration_since(self.started))
        {
            span.set_attribute(KeyValue::new(
                attribute::GEN_AI_RESPONSE_TIME_TO_FIRST_CHUNK,
                first.as_secs_f64(),
            ));
        }
        signals.usage(&self.context, outcome, &dimensions);
        signals
            .duration
            .record(self.started.elapsed().as_secs_f64(), &dimensions);
        span.set_attribute(KeyValue::new(OUTCOME, outcome.result));
        span.end();
    }
}

#[must_use]
pub struct ProviderRequest(Option<Context>);

impl ProviderRequest {
    pub fn start(parent: &Context, method: &str) -> Self {
        Self::with_tracer(&global::tracer(SCOPE), parent, method)
    }

    pub(super) fn with_tracer<T: Tracer>(tracer: &T, parent: &Context, method: &str) -> Self
    where
        T::Span: Send + Sync + 'static,
    {
        if !parent.span().is_recording() {
            return Self(None);
        }
        let method = match method {
            "POST" => "POST",
            "GET" => "GET",
            _ => "_OTHER",
        };
        let span = tracer
            .span_builder(method)
            .with_kind(SpanKind::Client)
            .with_attributes([KeyValue::new(attribute::HTTP_REQUEST_METHOD, method)])
            .start_with_context(tracer, parent);
        Self(Some(Context::new().with_span(span)))
    }

    pub fn complete(mut self, status: Option<u16>) {
        let Some(context) = self.0.take() else { return };
        let span = context.span();
        let error = match status {
            Some(code @ 100..=599) => {
                span.set_attribute(KeyValue::new(attribute::HTTP_RESPONSE_STATUS_CODE, i64::from(code)));
                (code >= 400).then(|| code.to_string())
            }
            _ => Some("unavailable".to_owned()),
        };
        if let Some(error) = error {
            span.set_attribute(KeyValue::new(attribute::ERROR_TYPE, error.clone()));
            span.set_status(Status::error(error));
        }
        span.end();
    }
}

impl Drop for ProviderRequest {
    fn drop(&mut self) {
        if let Some(context) = self.0.take() {
            context
                .span()
                .set_attribute(KeyValue::new(attribute::ERROR_TYPE, "interrupted"));
            context.span().set_status(Status::error("interrupted"));
            context.span().end();
        }
    }
}
