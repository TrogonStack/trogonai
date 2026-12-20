//! Keep global provider changes isolated from transport tests.
use durable_nats_tracing::{client, inject, operation, server};
use opentelemetry::trace::{FutureExt, Status, TraceContextExt, Tracer};
use opentelemetry::{global, Context};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};

#[tokio::test]
async fn request_context_is_scoped_and_respects_the_remote_sampling_decision() {
    client("disabled", "nats", async {
        inject(|_, _| panic!("no context to propagate"));
        Ok::<_, ()>(())
    })
    .await
    .unwrap();

    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    global::set_tracer_provider(provider.clone());
    let tracer = global::tracer("test");
    let ambient = Context::current_with_span(tracer.start("ambient"));
    let local = ambient.span().span_context().clone();
    let remote = Context::current_with_span(tracer.start("remote"));
    let mut header = String::new();
    async {
        inject(|key, value| {
            assert_eq!(key, "traceparent");
            header = value.to_owned();
        });
    }
    .with_context(remote.clone())
    .await;

    async {
        server("connect", Some("malformed"), Some("key=value"), async {
            tokio::task::yield_now().await;
            assert_eq!(
                Context::current().span().span_context().trace_id(),
                local.trace_id()
            );
        })
        .await;
        server("nats", Some(&header), None, async {
            operation("fail", async { Err::<(), _>("private-error") })
                .await
                .unwrap_err();
        })
        .await;
        let unsampled = format!("{}00", &header[..header.len() - 2]);
        server("nats", Some(&unsampled), None, async {
            assert!(!Context::current().span().is_recording());
            inject(|_, value| assert!(value.ends_with("-00")));
        })
        .await;
        assert_eq!(Context::current().span().span_context(), &local);
    }
    .with_context(ambient)
    .await;

    let spans = exporter.get_finished_spans().unwrap();
    let http = spans.iter().find(|s| s.name == "POST").unwrap();
    assert_eq!(http.parent_span_id, local.span_id());
    assert!(http.span_context.trace_state().get("key").is_none());
    let mut requests = spans.iter().filter(|s| s.name == "process request");
    let request = requests.next().unwrap();
    assert!(requests.next().is_none());
    assert_eq!(
        request.parent_span_id,
        remote.span().span_context().span_id()
    );
    assert_eq!(request.links.links[0].span_context, local);
    let failure = spans.iter().find(|s| s.name == "fail").unwrap();
    assert_eq!(failure.status, Status::error("operation failed"));
    assert_eq!(failure.parent_span_id, request.span_context.span_id());
}
