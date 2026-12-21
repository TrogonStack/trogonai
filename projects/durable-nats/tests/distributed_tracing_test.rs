//! A dedicated test binary keeps the global OpenTelemetry provider isolated.
use std::sync::Arc;

use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::network::{NatsNetwork, Network, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use opentelemetry::trace::{FutureExt, SpanContext, SpanKind, TraceContextExt, TraceState, Tracer};
use opentelemetry::{global, Context};
use opentelemetry_sdk::trace::{InMemorySpanExporter, Sampler, SdkTracerProvider, SpanData};

#[path = "common/transport.rs"]
mod transport;
use transport::{start_http_server, start_nats_server, Broker};

const ORIGIN: &str = "private-tracing-origin";

async fn create(network: Arc<dyn Network>, name: &'static str) -> anyhow::Result<()> {
    let client = PromiseClient::new(Arc::new(Transport::new(network, ORIGIN)));
    let id = format!("private-promise-{name}");
    let timeout = chrono::Utc::now().timestamp_millis() + 3_600_000;
    let tracer = global::tracer("test");
    let upstream = tracer.start("upstream");
    let upstream = Context::current_with_span(upstream);
    let span = upstream.span();
    let sc = span.span_context();
    let remote = Context::new().with_remote_span_context(SpanContext::new(
        sc.trace_id(),
        sc.span_id(),
        sc.trace_flags(),
        true,
        TraceState::from_key_value([("fixture", name)])?,
    ));
    let parent = tracer.start_with_context(name, &remote);
    let (promise, _) = client
        .create(CreateOptions::new(&id, timeout))
        .with_context(Context::current_with_span(parent))
        .await?;
    assert_eq!(promise.id, id);
    Ok(())
}

fn child<'a>(spans: &'a [SpanData], parent: &SpanData, name: &str) -> &'a SpanData {
    spans
        .iter()
        .find(|span| {
            span.name == name
                && span.parent_span_id == parent.span_context.span_id()
                && span.span_context.trace_id() == parent.span_context.trace_id()
        })
        .unwrap_or_else(|| panic!("missing {name} under {}", parent.name))
}

fn check_trace(spans: &[SpanData], root: &str, server_name: &str, kind: SpanKind, phases: &[&str]) {
    let root = spans.iter().find(|span| span.name == root).unwrap();
    let call = child(spans, root, "call engine");
    child(spans, call, "prepare request");
    let client = child(spans, call, "send request");
    assert_eq!(client.span_kind, SpanKind::Client);
    for phase in phases {
        child(spans, client, phase);
    }
    let server = child(spans, client, server_name);
    assert_eq!(server.span_kind, kind);
    assert!(server.parent_span_is_remote);
    assert_eq!(
        server.span_context.trace_state().get("fixture"),
        Some(root.name.as_ref())
    );
    let executor = child(spans, server, "execute request");
    child(spans, executor, "load state");
    child(spans, executor, "save state");
    if kind == SpanKind::Consumer {
        child(spans, server, "publish reply");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn sdk_requests_cross_the_wire_and_reach_the_same_executor() -> anyhow::Result<()> {
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_sampler(Sampler::AlwaysOn)
        .with_simple_exporter(exporter.clone())
        .build();
    global::set_tracer_provider(provider.clone());

    let broker = Broker::start().await?;
    let nats = start_nats_server(&broker).await?;
    let (address, http) = start_http_server(&broker).await?;
    let native = NatsNetwork::from_client(broker.nc.clone(), ORIGIN);
    let connect = ConnectNetwork::new(&broker.nats_url, ORIGIN, format!("http://{address}"));
    create(Arc::new(native), "native").await?;
    create(Arc::new(connect), "connect").await?;
    nats.stop().await;
    http.stop().await;

    let spans = exporter.get_finished_spans()?;
    provider.shutdown()?;
    check_trace(
        &spans,
        "native",
        "process request",
        SpanKind::Consumer,
        &["subscribe inbox", "publish request", "await reply"],
    );
    check_trace(
        &spans,
        "connect",
        "POST",
        SpanKind::Server,
        &["send HTTP request", "read HTTP response"],
    );
    for span in &spans {
        assert!(!span.name.contains("private-"));
        assert!(span
            .attributes
            .iter()
            .all(|attr| !attr.value.to_string().contains("private-")));
    }
    let (state, _) = durable_nats::store::load_state_direct(&broker.kv, ORIGIN)
        .await?
        .expect("persisted origin");
    assert_eq!(state.promises.len(), 2);
    let encoded = serde_json::to_string(&state)?.to_ascii_lowercase();
    assert!(!encoded.contains("traceparent"));
    assert!(!encoded.contains("tracestate"));
    Ok(())
}
