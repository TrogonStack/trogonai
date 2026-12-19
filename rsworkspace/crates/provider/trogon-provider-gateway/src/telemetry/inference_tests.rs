use super::*;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{HeaderValue, header};
use futures_util::{StreamExt, stream};
use opentelemetry::trace::TracerProvider;
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider, SpanData};

const PARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
const DELTA: &[u8] = b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"private-answer\"}\n\n";
const DONE: &[u8] = b"data: {\"type\":\"response.completed\",\"response\":{\"id\":\"private-r\",\"usage\":{\"input_tokens\":19,\"output_tokens\":3}}}\n\n";

fn value(span: &SpanData, key: &str) -> Option<String> {
    span.attributes
        .iter()
        .find(|a| a.key.as_str() == key)
        .map(|a| a.value.to_string())
}

struct Capture {
    provider: SdkTracerProvider,
    spans: InMemorySpanExporter,
}

impl Capture {
    fn new() -> Self {
        let spans = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder().with_simple_exporter(spans.clone()).build();
        Self { provider, spans }
    }

    fn start(&self, ingress: Ingress) -> Record {
        self.admitted(ingress, "gpt-6")
    }

    fn admitted(&self, ingress: Ingress, model: &str) -> Record {
        let record = self.http(ingress);
        record
            .context
            .get::<Call>()
            .unwrap()
            .get_or_init(|| client::Inference::start(&self.provider.tracer(SCOPE), &record.context, model));
        record
    }

    fn http(&self, ingress: Ingress) -> Record {
        let parent = ingress.parent(&HeaderMap::from_iter([
            (
                header::HeaderName::from_static("traceparent"),
                HeaderValue::from_static(PARENT),
            ),
            (
                header::HeaderName::from_static("tracestate"),
                HeaderValue::from_static("tenant=private"),
            ),
            (header::AUTHORIZATION, HeaderValue::from_static("private")),
        ]));
        let name = if ingress == Ingress::Console {
            "POST /auth/chatgpt/test"
        } else {
            "POST /v1/responses"
        };
        Record::start(
            &self.provider.tracer(SCOPE),
            ingress,
            Operation::Responses,
            &parent,
            name.to_owned(),
            Vec::new(),
            Arc::new(Signals::new(global::meter(SCOPE))),
        )
    }

    fn completed(&self, outcome: &str) -> SpanData {
        let mut spans = self.spans.get_finished_spans().unwrap();
        assert_eq!(spans.len(), 2);
        assert!(!format!("{spans:?}").contains("private"));
        let server = spans.pop().unwrap();
        let chat = spans.pop().unwrap();
        assert_eq!(server.span_kind, SpanKind::Server);
        assert_eq!(chat.span_kind, SpanKind::Client);
        assert_eq!(chat.parent_span_id, server.span_context.span_id());
        assert_eq!(value(&server, OUTCOME).as_deref(), Some(outcome));
        assert_eq!(value(&chat, OUTCOME).as_deref(), Some(outcome));
        assert_eq!(chat.status == Status::Unset, outcome == "completed");
        assert!(
            !server
                .attributes
                .iter()
                .any(|attr| attr.key.as_str().starts_with("gen_ai."))
        );
        assert!(chat.start_time >= server.start_time && chat.end_time <= server.end_time);
        server
    }

    fn chat(&self) -> SpanData {
        self.spans.get_finished_spans().unwrap().remove(0)
    }
}

fn reply(body: Body) -> Response {
    Response::builder()
        .header("x-trogonai-upstream", "1")
        .header("content-type", "text/event-stream")
        .header("x-provider-debug", "private")
        .body(body)
        .unwrap()
}

#[tokio::test]
async fn worker_observer_receives_usage_once_after_eof_and_never_on_cancellation() {
    let capture = Capture::new();
    let (sender, mut updates) = tokio::sync::mpsc::channel(1);
    for cancel in [false, true] {
        let source = stream::iter([DELTA, DONE].map(|bytes| Ok::<_, std::io::Error>(Bytes::from_static(bytes))));
        let mut response = reply(Body::from_stream(source));
        response.extensions_mut().insert(WorkerObserver(sender.clone()));
        let record = capture.start(Ingress::Worker);
        let trace = record.context.span().span_context().trace_id();
        let mut body = record.observe(response).into_body().into_data_stream();
        assert_eq!(body.next().await.unwrap().unwrap(), DELTA);
        assert!(updates.try_recv().is_err());
        if !cancel {
            assert_eq!(body.next().await.unwrap().unwrap(), DONE);
            assert!(updates.try_recv().is_err());
            assert!(body.next().await.is_none());
        }
        drop(body);
        let update = updates.try_recv().unwrap();
        assert_eq!(update.trace, trace);
        assert_eq!(update.outcome, if cancel { "cancelled" } else { "completed" });
        assert_eq!(update.input_tokens, (!cancel).then_some(19));
        assert_eq!(update.output_tokens, (!cancel).then_some(3));
        assert!(updates.try_recv().is_err());
    }
}

#[tokio::test]
async fn observes_through_eof_without_reframing_or_leaking_content() {
    let capture = Capture::new();
    let stream = stream::iter([DELTA, DONE].map(|bytes| Ok::<_, std::io::Error>(Bytes::from_static(bytes))));
    let response = capture
        .start(Ingress::Console)
        .observe(reply(Body::from_stream(stream)));
    let mut body = response.into_body().into_data_stream();
    for chunk in [DELTA, DONE] {
        assert_eq!(body.next().await.unwrap().unwrap(), chunk);
        assert!(capture.spans.get_finished_spans().unwrap().is_empty());
    }
    assert!(body.next().await.is_none());
    drop(body);
    let span = capture.completed("completed");
    assert_eq!(span.span_context.trace_id().to_string(), &PARENT[3..35]);
    assert_eq!(span.parent_span_id.to_string(), &PARENT[36..52]);
    assert_eq!(value(&span, "trogonai.stream.output_kind").as_deref(), Some("text"));
    let span = capture.chat();
    assert_eq!(span.name, "chat gpt-6");
    assert_eq!(value(&span, "gen_ai.operation.name").as_deref(), Some("chat"));
    assert_eq!(value(&span, "openai.api.type").as_deref(), Some("responses"));
    assert_eq!(value(&span, "gen_ai.provider.name").as_deref(), Some("openai"));
    assert_eq!(value(&span, "gen_ai.request.stream").as_deref(), Some("true"));
    assert_eq!(value(&span, "gen_ai.request.model").as_deref(), Some("gpt-6"));
    assert!(value(&span, "gen_ai.response.time_to_first_chunk").is_some());
    assert_eq!(value(&span, "gen_ai.usage.input_tokens").as_deref(), Some("19"));
    assert_eq!(value(&span, "gen_ai.usage.output_tokens").as_deref(), Some("3"));
    assert!(span.end_time >= span.start_time);
}

#[tokio::test]
async fn late_transport_error_beats_a_completed_frame() {
    let capture = Capture::new();
    let body = Body::from_stream(stream::iter([
        Ok(Bytes::from_static(DONE)),
        Err(std::io::Error::other("private")),
    ]));
    let reply = capture.start(Ingress::Worker).observe(reply(body));
    assert!(to_bytes(reply.into_body(), 16384).await.is_err());
    let span = capture.completed("interrupted");
    assert_eq!(
        value(&span, attribute::HTTP_RESPONSE_STATUS_CODE).as_deref(),
        Some("200")
    );
    assert_eq!(value(&capture.chat(), "gen_ai.usage.input_tokens"), None);
    assert_eq!(value(&span, "trogonai.caller").as_deref(), Some("worker"));
    assert_ne!(span.span_context.trace_id().to_string(), &PARENT[3..35]);
}

#[tokio::test]
async fn clean_but_truncated_stream_and_drop_are_distinct() {
    let capture = Capture::new();
    let mut native = reply(Body::from(DELTA));
    let reference = InvocationReference::from_invocation(Uuid::new_v4());
    native.extensions_mut().insert(reference);
    let response = capture.start(Ingress::Standalone).observe(native);
    assert!(!response.headers().contains_key(INVOCATION));
    assert_eq!(to_bytes(response.into_body(), 16384).await.unwrap(), DELTA);
    let span = capture.completed("incomplete");
    assert_eq!(value(&span, INVOCATION), Some(reference.to_hex()));
    assert_ne!(span.span_context.trace_id().to_string(), &PARENT[3..35]);
    let capture = Capture::new();
    drop(capture.start(Ingress::Worker).observe(reply(Body::from(DONE))));
    capture.completed("cancelled");
    let capture = Capture::new();
    drop(capture.start(Ingress::Console));
    capture.completed("cancelled");
}

#[tokio::test]
async fn dropping_after_a_terminal_failure_keeps_the_provider_reason_but_never_confirms_success() {
    let error = b"data: {\"type\":\"error\",\"error\":{\"code\":\"usage_limit_reached\",\"message\":\"private\"}}\n\n";
    let failed = b"data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"insufficient_quota\"}}}\n\n";
    for (frame, expected) in [
        (error.as_slice(), "usage_limit"),
        (failed.as_slice(), "quota"),
        (DELTA, "cancelled"),
        (DONE, "cancelled"),
    ] {
        let capture = Capture::new();
        let stream = stream::iter([DELTA, frame].map(|bytes| Ok::<_, std::io::Error>(Bytes::from_static(bytes))))
            .chain(stream::pending());
        let response = capture
            .start(Ingress::Console)
            .observe(reply(Body::from_stream(stream)));
        let mut body = response.into_body().into_data_stream();
        assert_eq!(body.next().await.unwrap().unwrap(), DELTA);
        assert_eq!(body.next().await.unwrap().unwrap(), frame);
        drop(body);
        let span = capture.completed(expected);
        assert_eq!(value(&span, "trogonai.stream.output_kind"), None);
    }
}

#[tokio::test]
async fn http_success_cannot_mask_stream_failure_or_relay_refusal() {
    let capture = Capture::new();
    let bytes = b"data: {\"type\":\"error\",\"code\":\"usage_limit_reached\",\"message\":\"private\"}\n\n";
    let response = capture
        .start(Ingress::Worker)
        .observe(reply(Body::from(bytes.as_slice())));
    assert_eq!(to_bytes(response.into_body(), 16384).await.unwrap(), bytes.as_slice());
    let span = capture.completed("usage_limit");
    assert_eq!(span.status, Status::Unset);
    assert_eq!(value(&span, attribute::ERROR_TYPE), None);
    assert_eq!(
        value(&span, attribute::HTTP_RESPONSE_STATUS_CODE).as_deref(),
        Some("200")
    );
    let capture = Capture::new();
    let response = Response::builder()
        .status(502)
        .header("trogon-relay-rejected-status", "200")
        .body(Body::empty())
        .unwrap();
    assert_eq!(capture.start(Ingress::Console).observe(response).status(), 502);
    let span = capture.completed("rejected");
    assert_eq!(
        value(&span, attribute::HTTP_RESPONSE_STATUS_CODE).as_deref(),
        Some("502")
    );
    assert_eq!(value(&span, attribute::ERROR_TYPE).as_deref(), Some("502"));
    assert!(matches!(span.status, Status::Error { .. }));
}

#[test]
fn malformed_duplicate_or_external_parents_cannot_control_sampling() {
    for v in [
        "bogus",
        &PARENT.replace("-01", "-00"),
        &PARENT.replace("4bf92f3577b34da6a3ce929d0e0e4736", "00000000000000000000000000000000"),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert("traceparent", v.parse().unwrap());
        assert!(!Ingress::Console.parent(&headers).span().span_context().is_valid());
    }
    let mut headers = HeaderMap::new();
    headers.append("traceparent", PARENT.parse().unwrap());
    headers.append("traceparent", PARENT.parse().unwrap());
    assert!(!Ingress::Console.parent(&headers).span().span_context().is_valid());
    assert!(Ingress::Console.operation("/auth/chatgpt/ledger").is_none());
    assert!(Ingress::Worker.operation("/auth/chatgpt/test").is_none());
    assert!(Ingress::Standalone.operation("/-/readiness").is_none());
}

#[test]
fn rejected_provider_success_keeps_two_independent_http_statuses() {
    let capture = Capture::new();
    let record = capture.start(Ingress::Console);
    let client = &record.context.get::<Call>().unwrap().get().unwrap().context;
    ProviderRequest::with_tracer(&capture.provider.tracer(SCOPE), client, "POST").complete(Some(200));
    let refused = Response::builder()
        .status(502)
        .header("trogon-relay-rejected-status", "200")
        .body(Body::empty())
        .unwrap();
    assert_eq!(record.observe(refused).status(), 502);
    let spans = capture.spans.get_finished_spans().unwrap();
    let [post, chat, server] = spans.as_slice() else {
        panic!("missing trace boundary")
    };
    assert_eq!(
        value(server, attribute::HTTP_RESPONSE_STATUS_CODE).as_deref(),
        Some("502")
    );
    assert_eq!(value(server, attribute::ERROR_TYPE).as_deref(), Some("502"));
    assert_eq!(value(chat, attribute::ERROR_TYPE).as_deref(), Some("rejected"));
    assert_eq!(post.parent_span_id, chat.span_context.span_id());
    assert_eq!(post.span_kind, SpanKind::Client);
    assert_eq!(post.status, Status::Unset);
    assert_eq!(
        value(post, attribute::HTTP_RESPONSE_STATUS_CODE).as_deref(),
        Some("200")
    );
}

#[test]
fn denied_or_duplicate_requests_never_begin_inference() {
    for (code, reason) in [
        (400, "invalid"),
        (401, "unauthorized"),
        (403, "denied"),
        (409, "duplicate"),
        (429, "rate_limited"),
    ] {
        let capture = Capture::new();
        let response = Response::builder().status(code).body(Body::empty()).unwrap();
        assert_eq!(capture.http(Ingress::Worker).observe(response).status(), code);
        let spans = capture.spans.get_finished_spans().unwrap();
        let [server] = spans.as_slice() else {
            panic!("unexpected inference")
        };
        assert_eq!(server.status, Status::Unset);
        assert_eq!(value(server, attribute::ERROR_TYPE), None);
        assert_eq!(value(server, OUTCOME).as_deref(), Some(reason));
        assert_eq!(
            value(server, attribute::HTTP_RESPONSE_STATUS_CODE),
            Some(code.to_string())
        );
    }
}

#[test]
fn provider_client_errors_are_separate_from_expected_server_denials() {
    for code in [401, 403, 429, 503] {
        let capture = Capture::new();
        let record = capture.http(Ingress::Console);
        ProviderRequest::with_tracer(&capture.provider.tracer(SCOPE), &record.context, "GET").complete(Some(code));
        let response = Response::builder().status(code).body(Body::empty()).unwrap();
        drop(record.observe(response));
        let spans = capture.spans.get_finished_spans().unwrap();
        let [upstream, server] = spans.as_slice() else {
            panic!("missing client or server")
        };
        assert_eq!(upstream.name, "GET");
        assert_eq!(value(upstream, attribute::ERROR_TYPE), Some(code.to_string()));
        assert!(matches!(upstream.status, Status::Error { .. }));
        assert_eq!(server.status == Status::Unset, code < 500);
    }
}

#[tokio::test]
async fn private_models_are_omitted_even_on_success() {
    let capture = Capture::new();
    let record = capture.admitted(Ingress::Worker, "gpt-private-tenant");
    let body = b"data: {\"type\":\"response.completed\",\"response\":{\"model\":\"private-model\",\"status\":\"completed\",\"output\":[]}}\n\n";
    let response = record.observe(reply(Body::from(body.as_slice())));
    assert_eq!(to_bytes(response.into_body(), 16384).await.unwrap(), body.as_slice());
    capture.completed("completed");
    let chat = capture.chat();
    assert_eq!(chat.name, "chat");
    assert_eq!(value(&chat, attribute::GEN_AI_REQUEST_MODEL), None);
    assert_eq!(value(&chat, attribute::GEN_AI_RESPONSE_MODEL), None);
    assert_eq!(value(&chat, attribute::GEN_AI_RESPONSE_TIME_TO_FIRST_CHUNK), None);
}

#[test]
fn worker_diagnostics_consume_only_one_exact_client_label() {
    let mut headers = HeaderMap::new();
    assert!(!take_codex_label(&mut headers));
    headers.append("x-trogonai-client", HeaderValue::from_static("private"));
    assert!(!take_codex_label(&mut headers));
    headers.append("x-trogonai-client", HeaderValue::from_static("codex"));
    assert!(!take_codex_label(&mut headers));
    headers.insert("x-trogonai-client", HeaderValue::from_static("codex"));
    assert!(take_codex_label(&mut headers));
    assert!(headers.is_empty());
}

#[test]
fn telemetry_never_uses_custom_methods_or_headers_as_attribute_values() {
    let capture = Capture::new();
    let record = capture.http(Ingress::Standalone);
    let tracer = capture.provider.tracer(SCOPE);
    let cancelled = ProviderRequest::with_tracer(&tracer, &record.context, "private-user-method");
    drop(cancelled);
    ProviderRequest::with_tracer(&tracer, &record.context, "POST").complete(None);
    let spans = capture.spans.get_finished_spans().unwrap();
    assert!(!format!("{spans:?}").contains("private"));
    assert_eq!(spans[0].name, "_OTHER");
    assert_eq!(value(&spans[0], attribute::ERROR_TYPE).as_deref(), Some("interrupted"));
    assert_eq!(value(&spans[1], attribute::ERROR_TYPE).as_deref(), Some("unavailable"));
    assert!(
        spans
            .iter()
            .all(|s| value(s, attribute::HTTP_RESPONSE_STATUS_CODE).is_none())
    );
}
