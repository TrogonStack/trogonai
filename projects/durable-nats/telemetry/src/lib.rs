//! Request-scoped OpenTelemetry instrumentation shared by the engine and Rust SDK.
use opentelemetry::{
    global,
    propagation::{Extractor, Injector, TextMapPropagator},
    trace::{FutureExt, Link, SpanKind, Status, TraceContextExt, Tracer},
    Context, KeyValue,
};
use opentelemetry_sdk::propagation::TraceContextPropagator;
use std::future::Future;

#[cfg(feature = "otlp")]
mod sampling;
#[cfg(feature = "otlp")]
mod shutdown;
#[cfg(feature = "otlp")]
pub use sampling::local_sampling;
#[cfg(feature = "otlp")]
pub use shutdown::shutdown;

struct Headers<'a> {
    parent: Option<&'a str>,
    state: Option<&'a str>,
}

impl Extractor for Headers<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        match key {
            "traceparent" => self.parent,
            "tracestate" => self.state,
            _ => None,
        }
    }

    fn keys(&self) -> Vec<&str> {
        ["traceparent", "tracestate"]
            .into_iter()
            .filter(|k| self.get(k).is_some())
            .collect()
    }
}

struct Writer<F>(F);

impl<F: FnMut(&'static str, &str)> Injector for Writer<F> {
    fn set(&mut self, key: &str, value: String) {
        match key {
            "traceparent" => (self.0)("traceparent", &value),
            "tracestate" if !value.is_empty() => (self.0)("tracestate", &value),
            _ => {}
        }
    }
}

pub fn inject(write: impl FnMut(&'static str, &str)) {
    TraceContextPropagator::new().inject(&mut Writer(write));
}

pub fn error() {
    Context::map_current(|cx| cx.span().set_status(Status::error("operation failed")));
}

pub fn operation<T, E>(
    name: &'static str,
    future: impl Future<Output = Result<T, E>>,
) -> impl Future<Output = Result<T, E>> {
    let span = global::tracer("durable-nats").start(name);
    run(Context::current_with_span(span), future)
}

pub fn client<T, E>(
    name: &'static str,
    transport: &'static str,
    future: impl Future<Output = Result<T, E>>,
) -> impl Future<Output = Result<T, E>> {
    let tracer = global::tracer("durable-nats");
    let span = tracer
        .span_builder(name)
        .with_kind(SpanKind::Client)
        .with_attributes([KeyValue::new("durable_nats.transport", transport)])
        .start(&tracer);
    run(Context::current_with_span(span), future)
}

fn run<T, E>(
    cx: Context,
    future: impl Future<Output = Result<T, E>>,
) -> impl Future<Output = Result<T, E>> {
    use futures_util::TryFutureExt;
    future.inspect_err(|_| error()).with_context(cx)
}

/// Each call processes exactly one request. Preserve any ambient operation as a link.
pub fn server<T>(
    transport: &'static str,
    parent: Option<&str>,
    state: Option<&str>,
    future: impl Future<Output = T>,
) -> impl Future<Output = T> {
    let ambient = Context::current();
    let remote = TraceContextPropagator::new()
        .extract_with_context(&Context::new(), &Headers { parent, state });
    let (name, kind) = if transport == "nats" {
        ("process request", SpanKind::Consumer)
    } else {
        ("POST", SpanKind::Server)
    };
    let tracer = global::tracer("durable-nats");
    let mut builder = tracer
        .span_builder(name)
        .with_kind(kind)
        .with_attributes([KeyValue::new("durable_nats.transport", transport)]);
    let parent = if remote.span().span_context().is_valid() {
        if ambient.span().span_context().is_valid() {
            builder = builder.with_links(vec![Link::with_context(
                ambient.span().span_context().clone(),
            )]);
        }
        &remote
    } else {
        &ambient
    };
    let span = builder.start_with_context(&tracer, parent);
    future.with_context(ambient.with_span(span))
}

/// Standalone executables own the provider. Libraries use the application's provider.
#[cfg(feature = "otlp")]
pub fn init(service: &'static str) -> Option<opentelemetry_sdk::trace::SdkTracerProvider> {
    use opentelemetry_sdk::{trace::SdkTracerProvider, Resource};
    if std::env::var("OTEL_SDK_DISABLED").is_ok_and(|v| v.eq_ignore_ascii_case("true"))
        || ![
            "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
            "OTEL_EXPORTER_OTLP_ENDPOINT",
        ]
        .iter()
        .any(|key| std::env::var(key).is_ok_and(|v| !v.trim().is_empty()))
    {
        return None;
    }
    let Ok(exporter) = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .build()
    else {
        eprintln!("OTLP trace exporter unavailable, continuing without tracing");
        return None;
    };
    let provider = SdkTracerProvider::builder()
        .with_sampler(local_sampling(
            opentelemetry_sdk::trace::Config::default().sampler,
        ))
        .with_resource(Resource::builder().with_service_name(service).build())
        .with_batch_exporter(exporter)
        .build();
    global::set_tracer_provider(provider.clone());
    Some(provider)
}
