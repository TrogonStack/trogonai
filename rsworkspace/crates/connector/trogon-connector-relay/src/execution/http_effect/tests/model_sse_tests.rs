use super::*;
use crate::execution::http_admission::{ResponseMode, stream_channel as channel};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc::Receiver;

const BODY: &[u8] = br#"{"model":"m","messages":[{"role":"user","content":"hello"}],"stream":true}"#;
const ACCEPT: &[(&str, &str)] = &[("accept", "text/event-stream"), ("anthropic-version", "2023-06-01")];

struct SendProbe(mpsc::Sender<Option<u16>>);

impl HttpSendObserver for SendProbe {
    fn start(
        &self,
        grant: &ConnectionGrantRef,
        invocation: &InvocationId,
        method: &str,
    ) -> Option<Box<dyn FnOnce(Option<u16>) + Send>> {
        assert_eq!(grant, &grant_ref());
        assert_eq!(invocation.value, "invocation");
        assert_eq!(method, "POST");
        let sender = self.0.clone();
        Some(Box::new(move |status| sender.send(status).unwrap()))
    }
}

fn invocation() -> InvocationId {
    InvocationId {
        value: "invocation".to_owned(),
    }
}

fn streaming_binding(port: u16) -> AdmittedHttpBinding {
    let mut proxy = binding(port).binding().clone();
    proxy.transport_profile = HttpTransportProfile::ModelSseHttpsV1.into();
    AdmittedHttpBinding::new(proxy, grant_ref(), 1).unwrap()
}

fn streaming_effect(port: u16, limits: TransportLimits) -> HttpEffect {
    let mut catalog = profile(port, Placement::Bearer(Box::default()));
    catalog.transport_profile = HttpTransportProfile::ModelSseHttpsV1.into();
    HttpEffect::new(
        streaming_binding(port),
        catalog,
        Vec::new(),
        EgressPolicy::loopback_fixture(),
        limits,
        Arc::new(ConcurrencyBudget::default()),
    )
    .unwrap()
}

#[test]
fn requires_a_listener_and_matching_catalog_grant_and_model_request() {
    let effect = streaming_effect(9, TransportLimits::platform());
    let binding_sse = streaming_binding(9);
    let headers = signed_headers(BODY, ACCEPT);
    let (sender, receiver) = channel(1);
    let valid = request("POST", "/v1/messages", &headers, BODY);
    assert!(effect.prepare_request(&binding_sse, &valid).is_err());
    let valid = valid.with_stream_sender(&sender);
    assert!(effect.prepare_request(&binding_sse, &valid).is_ok());
    assert!(
        AdmittedHttpBinding::new_file_import(binding_sse.binding().clone(), binding_sse.grant().clone(), 1).is_err()
    );
    assert!(effect.prepare_request(&binding(9), &valid).is_err());
    for (method, path, body, headers) in [
        ("PUT", "/v1/messages", BODY, ACCEPT),
        ("POST", "/v1/other", BODY, ACCEPT),
        ("POST", "/v1/messages?a=b", BODY, ACCEPT),
        ("POST", "/v1/messages", BODY, &[]),
        ("POST", "/v1/messages", BODY, &ACCEPT[..1]),
        ("POST", "/v1/messages", BODY, &ACCEPT[1..]),
        (
            "POST",
            "/v1/messages",
            BODY,
            &[("accept", "application/json"), ("anthropic-version", "2023-06-01")],
        ),
        ("POST", "/v1/messages", br#"{"stream":false}"#, ACCEPT),
        ("POST", "/v1/messages", br#"{"stream":false,"stream":true}"#, ACCEPT),
        ("POST", "/v1/messages", br#"[true]"#, ACCEPT),
        ("POST", "/v1/messages", br#"{}"#, ACCEPT),
    ] {
        let signed = signed_headers(body, headers);
        let req = request(method, path, &signed, body).with_stream_sender(&sender);
        assert!(effect.prepare_request(&binding_sse, &req).is_err());
    }
    drop(receiver);
    assert!(effect.prepare_request(&binding_sse, &valid).is_err());
}

#[test]
fn refuses_finite_catalog_and_non_bearer_streaming_bindings() {
    let mut basic = profile(9, Placement::Basic(Box::default()));
    basic.transport_profile = HttpTransportProfile::ModelSseHttpsV1.into();
    for catalog in [profile(9, Placement::Bearer(Box::default())), basic] {
        assert!(matches!(
            HttpEffect::new(
                streaming_binding(9),
                catalog,
                Vec::new(),
                EgressPolicy::loopback_fixture(),
                TransportLimits::platform(),
                Arc::new(ConcurrencyBudget::default()),
            ),
            Err(HttpEffectError::InvalidProfile)
        ));
    }
}

async fn split_response(echo: bool) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let effect = streaming_effect(port, TransportLimits::platform());
    let binding = streaming_binding(port);
    let headers = signed_headers(
        BODY,
        &[
            ("accept", "text/event-stream"),
            ("anthropic-version", "2023-06-01"),
            ("anthropic-beta", "tools-2024-05-16"),
        ],
    );
    let (sender, mut receiver) = channel(1);
    let req = request("POST", "/v1/messages?beta=true", &headers, BODY).with_stream_sender(&sender);
    let token = uuid::Uuid::new_v4().simple().to_string();
    let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
        token.as_bytes().to_vec(),
    )));
    let first = b"event: content_block_start\ndata: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\"}}\n\n";
    let last = b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    let serve = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut data = Vec::new();
        while !data.ends_with(BODY) {
            assert!(socket.read_buf(&mut data).await.unwrap() > 0);
        }
        assert!(data.starts_with(b"POST /v1/messages?beta=true HTTP/1.1\r\n"));
        assert!(find_subslice(&data, b"anthropic-beta: tools-2024-05-16\r\n").is_some());
        assert!(find_subslice(&data, token.as_bytes()).is_some());
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap();
        let mut initial = first.to_vec();
        if echo {
            initial.extend_from_slice(&token.as_bytes()[..8]);
        }
        write_chunk(&mut socket, &initial).await;
        // The upstream cannot finish until the client receives the first event.
        expect_event(&mut receiver, first).await;
        if echo {
            write_chunk(&mut socket, &token.as_bytes()[8..]).await;
        } else {
            write_chunk(&mut socket, last).await;
            expect_event(&mut receiver, last).await;
        }
        socket.write_all(b"0\r\n\r\n").await.unwrap();
    };
    let (_, result) = tokio::join!(serve, effect.dispatch(&binding, req, Some(&credential)));
    if echo {
        assert!(matches!(
            result,
            Err(HttpEffectError::ProviderResponse {
                source: TransportError::CredentialEcho,
                ..
            })
        ));
    } else {
        let response = result.unwrap();
        assert!(response.body().is_empty());
        assert_eq!(response.streamed_bytes, Some((first.len() + last.len()) as u64));
    }
    assert!(receiver.is_empty());
}

async fn expect_event(receiver: &mut Receiver<Vec<u8>>, expected: &[u8]) {
    let mut data = Vec::new();
    while data.len() < expected.len() {
        data.extend(receiver.recv().await.unwrap());
    }
    assert!(data == expected);
}

async fn write_chunk(socket: &mut tokio::net::TcpStream, bytes: &[u8]) {
    socket
        .write_all(format!("{:x}\r\n", bytes.len()).as_bytes())
        .await
        .unwrap();
    socket.write_all(bytes).await.unwrap();
    socket.write_all(b"\r\n").await.unwrap();
}

#[tokio::test]
async fn streams_before_upstream_eof_and_keeps_a_split_echo_private() {
    for echo in [false, true] {
        tokio::time::timeout(Duration::from_secs(8), split_response(echo))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn native_responses_streams_generic_events_before_eof() {
    let first = b"\xef\xbb\xbf: ping\r\n\r\nevent: response.created\r\ndata: {\"type\":\"response.created\"}\r\n\r\n";
    let last = b"data: {\"type\":\"response.completed\"}\n\n";
    for (header, echo) in [
        ("Content-Type: application/octet-stream\r\n", false),
        ("", false),
        ("Content-Type: text/plain\r\n", false),
        ("Content-Type: application/octet-stream\r\n", true),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (observer, statuses) = mpsc::channel();
        let mut effect = streaming_effect(port, TransportLimits::platform()).with_send_observer(SendProbe(observer));
        effect.enable_native_responses();
        let binding = streaming_binding(port);
        let headers = signed_headers(BODY, &ACCEPT[..1]);
        let (sender, mut receiver) = channel(1);
        let req = request("POST", "/v1/responses", &headers, BODY).with_stream_sender(&sender);
        let token = uuid::Uuid::new_v4().simple().to_string();
        let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
            token.as_bytes().to_vec(),
        )));
        let serve = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut data = Vec::new();
            while !data.ends_with(BODY) {
                assert!(socket.read_buf(&mut data).await.unwrap() > 0);
            }
            let head = format!("HTTP/1.1 200 OK\r\n{header}Transfer-Encoding: chunked\r\n\r\n");
            socket.write_all(head.as_bytes()).await.unwrap();
            for bytes in first.chunks(7) {
                write_chunk(&mut socket, bytes).await;
            }
            let received = tokio::time::timeout(Duration::from_secs(3), expect_event(&mut receiver, first)).await;
            assert!(received.is_ok(), "generic Responses event was buffered until EOF");
            assert!(
                statuses.try_recv().is_err(),
                "provider span ended before the final event"
            );
            if echo {
                write_chunk(&mut socket, &token.as_bytes()[..8]).await;
                write_chunk(&mut socket, &token.as_bytes()[8..]).await;
            } else {
                write_chunk(&mut socket, last).await;
            }
            socket.write_all(b"0\r\n\r\n").await.unwrap();
        };
        let id = invocation();
        let (_, result) = tokio::join!(serve, effect.dispatch_authorized(&binding, req, Some(&credential), &id));
        assert_eq!(statuses.try_recv().unwrap(), Some(200));
        assert!(statuses.try_recv().is_err());
        if echo {
            assert!(matches!(
                result,
                Err(HttpEffectError::ProviderResponse {
                    source: TransportError::CredentialEcho,
                    ..
                })
            ));
        } else {
            assert_eq!(result.unwrap().streamed_bytes, Some((first.len() + last.len()) as u64));
            expect_event(&mut receiver, last).await;
        }
        assert!(receiver.is_empty());
    }
}

#[tokio::test]
async fn a_finite_native_reply_restores_the_ordinary_budget_before_eof() {
    for kind in ["application/json", "text/plain"] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut effect = streaming_effect(port, TransportLimits::platform());
        effect.enable_native_responses();
        let binding = streaming_binding(port);
        let headers = signed_headers(BODY, &ACCEPT[..1]);
        let (sender, receiver) = channel(1);
        let req = request("POST", "/v1/responses", &headers, BODY).with_stream_sender(&sender);
        let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
            uuid::Uuid::new_v4().simple().to_string().into_bytes(),
        )));
        let serve = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut data = Vec::new();
            while !data.ends_with(BODY) {
                assert!(socket.read_buf(&mut data).await.unwrap() > 0);
            }
            let mut mode = sender.mode.subscribe();
            assert_eq!(*mode.borrow(), ResponseMode::ModelStream);
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nTransfer-Encoding: chunked\r\n\r\n");
            socket.write_all(head.as_bytes()).await.unwrap();
            write_chunk(&mut socket, b"{}\n\n").await;
            tokio::time::timeout(Duration::from_secs(3), mode.changed())
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(*mode.borrow(), ResponseMode::Buffered(_)));
            socket.write_all(b"0\r\n\r\n").await.unwrap();
        };
        let (_, result) = tokio::join!(serve, effect.dispatch(&binding, req, Some(&credential)));
        assert_eq!(result.unwrap().body(), b"{}\n\n");
        assert!(receiver.is_empty());
    }
}

#[tokio::test]
async fn native_responses_preserves_provider_status_type_and_uninterpreted_bytes() {
    let event = "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n";
    let quota = r#"{"error":{"type":"usage_limit_reached","message":"provider detail"}}"#;
    for (status, header, payload, expected_type) in [
        (200, "Content-Type: application/json", quota, "application/json"),
        (
            200,
            "Content-Type: application/json",
            r#"{"new_field": 1}"#,
            "application/json",
        ),
        (
            200,
            "Content-Type: text/plain; charset=utf-8",
            "provider text",
            "text/plain",
        ),
        (
            200,
            "Content-Type: application/octet-stream",
            "data: {\"type\":\"other\"}\n\n",
            "application/octet-stream",
        ),
        (200, "X-No-Type: yes", "data: invalid\n\n", "application/octet-stream"),
        (
            200,
            "Content-Type: text/plain",
            "data: {\"type\":\"response.created\"}\n",
            "text/plain",
        ),
        (200, "Content-Type: application/json", event, "application/json"),
        (
            429,
            "Content-Type: application/octet-stream",
            event,
            "application/octet-stream",
        ),
        (
            403,
            "Content-Type: Application/Problem+JSON; charset=\"UTF-8\"",
            quota,
            "application/problem+json",
        ),
        (500, "Content-Type: text/plain", "retry later", "text/plain"),
    ] {
        let raw = format!(
            "HTTP/1.1 {status} Provider\r\n{header}\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        );
        let (port, _captured, server) = serve_capture(raw.into_bytes());
        let mut effect = streaming_effect(port, TransportLimits::platform());
        effect.enable_native_responses();
        let (sender, receiver) = channel(1);
        let headers = signed_headers(BODY, &ACCEPT[..1]);
        let req = request("POST", "/v1/responses", &headers, BODY).with_stream_sender(&sender);
        let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
            uuid::Uuid::new_v4().simple().to_string().into_bytes(),
        )));
        let result = effect.dispatch(&streaming_binding(port), req, Some(&credential)).await;
        server.join().unwrap();
        assert!(receiver.is_empty());
        let response = result.expect("bounded native Responses reply");
        assert_eq!(response.status(), status);
        assert_eq!(response.body(), payload.as_bytes());
        assert!(
            response
                .headers()
                .iter()
                .any(|(name, value)| name == "content-type" && value == expected_type.as_bytes())
        );
    }
}

#[tokio::test]
async fn native_responses_keeps_the_strict_boundary_for_unapproved_or_unsafe_replies() {
    let token = uuid::Uuid::new_v4().simple().to_string();
    let echo = format!(r#"{{"error":{{"message":"{token}","code":"insufficient_quota"}}}}"#);
    let quota = r#"{"error":{"code":"insufficient_quota"}}"#;
    let oversized = "x".repeat(16 * 1024 + 1);
    for (enabled, path, status, header, payload) in [
        (true, "/v1/responses", 429, "application/json", oversized.as_str()),
        (false, "/v1/responses", 200, "application/json", quota),
        (true, "/v1/messages", 200, "application/json", quota),
        (true, "/v1/responses", 200, "application/json", echo.as_str()),
        (true, "/v1/responses", 429, "text/plain", echo.as_str()),
        (true, "/v1/responses", 200, "text/html", quota),
        (true, "/v1/responses", 302, "application/json", quota),
        (true, "/v1/responses", 200, "application/+json", quota),
        (true, "/v1/responses", 200, "application/foo/bar+json", quota),
        (
            true,
            "/v1/responses",
            200,
            "text/plain\r\nContent-Type: application/json",
            quota,
        ),
        (
            true,
            "/v1/responses",
            200,
            "application/json\r\nContent-Encoding: gzip",
            quota,
        ),
        (true, "/v1/responses", 200, "text/plain; charset=ascii", quota),
    ] {
        let raw = format!(
            "HTTP/1.1 {status} Provider\r\nContent-Type: {header}\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        );
        let (port, _captured, server) = serve_capture(raw.into_bytes());
        let (observer, statuses) = mpsc::channel();
        let mut effect = streaming_effect(port, TransportLimits::platform()).with_send_observer(SendProbe(observer));
        if enabled {
            effect.enable_native_responses();
        }
        let (sender, receiver) = channel(1);
        let headers = signed_headers(BODY, if path == "/v1/messages" { ACCEPT } else { &ACCEPT[..1] });
        let req = request("POST", path, &headers, BODY).with_stream_sender(&sender);
        let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
            token.as_bytes().to_vec(),
        )));
        let result = effect
            .dispatch_authorized(&streaming_binding(port), req, Some(&credential), &invocation())
            .await;
        server.join().unwrap();
        assert!(receiver.is_empty());
        assert!(matches!(result, Err(HttpEffectError::ProviderResponse { .. })));
        assert_eq!(statuses.try_recv().unwrap(), Some(status));
    }
}

#[tokio::test]
async fn only_dispatched_requests_report_a_transport_error() {
    let (port, _captured, server) = serve_capture(Vec::new());
    let (observer, statuses) = mpsc::channel();
    let effect = streaming_effect(port, TransportLimits::platform()).with_send_observer(SendProbe(observer));
    let binding = streaming_binding(port);
    let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
        uuid::Uuid::new_v4().simple().to_string().into_bytes(),
    )));
    let headers = signed_headers(BODY, &ACCEPT[..1]);
    let req = request("POST", "/v1/responses", &headers, BODY);
    assert!(
        effect
            .dispatch_authorized(&binding, req, Some(&credential), &invocation())
            .await
            .is_err()
    );
    assert!(statuses.try_recv().is_err());
    let (sender, _receiver) = channel(1);
    let req = req.with_stream_sender(&sender);
    assert!(
        effect
            .dispatch_authorized(&binding, req, Some(&credential), &invocation())
            .await
            .is_err()
    );
    server.join().unwrap();
    assert_eq!(statuses.try_recv(), Ok(None));
}

#[tokio::test]
async fn native_responses_forwards_quota_body_without_private_headers() {
    let refusal = r#"{"error":{"code":"insufficient_quota","message":"private provider detail","param":"account"}}"#;
    let raw = format!(
        "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nX-Provider-Detail: private\r\nContent-Length: {}\r\n\r\n{refusal}",
        refusal.len()
    );
    let (port, _captured, server) = serve_capture(raw.into_bytes());
    let mut effect = streaming_effect(port, TransportLimits::platform());
    effect.enable_native_responses();
    let body = br#"{"model":"m","input":"hello","stream":true}"#;
    let headers = signed_headers(body, &ACCEPT[..1]);
    let (sender, receiver) = channel(1);
    let req = request("POST", "/v1/responses", &headers, body).with_stream_sender(&sender);
    let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
        uuid::Uuid::new_v4().simple().to_string().into_bytes(),
    )));

    let result = effect.dispatch(&streaming_binding(port), req, Some(&credential)).await;
    server.join().unwrap();
    assert!(receiver.is_empty());
    assert!(matches!(*sender.mode.borrow(), ResponseMode::Buffered(_)));
    let response = result.expect("expected a finite provider refusal before any stream bytes");
    assert_eq!(response.status(), 429);
    assert_eq!(response.streamed_bytes, None);
    assert_eq!(response.provider_bytes_read, None);
    let headers = response.headers();
    assert!(
        headers
            .iter()
            .any(|(name, value)| name == "trogon-connection-response" && value == b"upstream")
    );
    assert!(
        headers
            .iter()
            .any(|(name, value)| name == "content-type" && value == b"application/json")
    );
    assert!(
        !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("x-provider-detail"))
    );
    assert_eq!(response.body(), refusal.as_bytes());
}

#[tokio::test]
async fn native_responses_streams_quoted_utf8_sse() {
    let event = "event: future\ndata: unknown\n\n";
    let raw = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=\"UTF-8\"\r\nContent-Length: {}\r\n\r\n{event}",
        event.len()
    );
    let (port, _captured, server) = serve_capture(raw.into_bytes());
    let mut effect = streaming_effect(port, TransportLimits::platform());
    effect.enable_native_responses();
    let (sender, mut receiver) = channel(1);
    let headers = signed_headers(BODY, &ACCEPT[..1]);
    let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
        uuid::Uuid::new_v4().simple().to_string().into_bytes(),
    )));
    let binding = streaming_binding(port);
    let dispatch = async move {
        let req = request("POST", "/v1/responses", &headers, BODY).with_stream_sender(&sender);
        effect.dispatch(&binding, req, Some(&credential)).await
    };
    let (result, ()) = tokio::join!(dispatch, expect_event(&mut receiver, event.as_bytes()));
    server.join().unwrap();
    assert_eq!(result.unwrap().streamed_bytes, Some(event.len() as u64));
}

#[tokio::test]
async fn rejects_wrong_status_media_coding_empty_or_oversized_streams() {
    for raw in [
        "HTTP/1.1 403 Forbidden\r\nContent-Type: text/event-stream\r\n\r\nno",
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n:hi\n",
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{}",
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Type: text/event-stream\r\n\r\nno",
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Encoding: gzip\r\n\r\nno",
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 0\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n12345\r\n0\r\n\r\n",
    ] {
        let (port, _captured, server) = serve_capture(raw.as_bytes().to_vec());
        let effect = streaming_effect(
            port,
            TransportLimits {
                max_response_content: 4,
                ..TransportLimits::platform()
            },
        );
        let (sender, receiver) = channel(1);
        let headers = signed_headers(BODY, &ACCEPT[..1]);
        let req = request("POST", "/v1/responses", &headers, BODY).with_stream_sender(&sender);
        let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
            uuid::Uuid::new_v4().simple().to_string().into_bytes(),
        )));
        let result = effect.dispatch(&streaming_binding(port), req, Some(&credential)).await;
        assert!(matches!(result, Err(HttpEffectError::ProviderResponse { .. })));
        assert!(receiver.is_empty());
        server.join().unwrap();
    }
}

#[tokio::test]
async fn responses_can_complete_after_the_buffered_http_deadline() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut effect = streaming_effect(port, TransportLimits::platform());
    effect.enable_native_responses();
    let binding = streaming_binding(port);
    let headers = signed_headers(BODY, &ACCEPT[..1]);
    let (sender, mut receiver) = channel(2);
    let req = request("POST", "/v1/responses", &headers, BODY).with_stream_sender(&sender);
    let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
        uuid::Uuid::new_v4().simple().to_string().into_bytes(),
    )));
    let first = b"data: {\"type\":\"response.created\"}\n\n";
    let last = b"data: {\"type\":\"response.completed\"}\n\n";
    let serve = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut data = Vec::new();
        while !data.ends_with(BODY) {
            assert!(socket.read_buf(&mut data).await.unwrap() > 0);
        }
        assert_eq!(*sender.mode.borrow(), ResponseMode::ModelStream);
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n",
            first.len() + last.len()
        );
        socket.write_all(head.as_bytes()).await.unwrap();
        socket.write_all(first).await.unwrap();
        expect_event(&mut receiver, first).await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(32)).await;
        tokio::time::resume();
        // A premature relay timeout can close the socket before this write.
        let _ = socket.write_all(last).await;
    };
    let (_, result) = tokio::join!(serve, effect.dispatch(&binding, req, Some(&credential)));
    assert!(
        result.is_ok(),
        "model stream cut short at the finite HTTP deadline: {:?}",
        result.err()
    );
    assert_eq!(result.unwrap().streamed_bytes, Some((first.len() + last.len()) as u64));
    drop(sender);
    expect_event(&mut receiver, last).await;
}

#[tokio::test]
async fn listener_backpressure_cannot_outlive_the_transport_deadline() {
    let (port, _captured, server) = serve_capture(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 9\r\n\r\n:ping123\n".to_vec(),
    );
    let effect = streaming_effect(
        port,
        TransportLimits {
            total_deadline: Duration::from_secs(1),
            ..TransportLimits::platform()
        },
    );
    let (sender, receiver) = channel(1);
    let _occupied = sender.chunks.reserve().await.unwrap();
    let headers = signed_headers(BODY, &ACCEPT[..1]);
    let req = request("POST", "/v1/responses", &headers, BODY).with_stream_sender(&sender);
    let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
        uuid::Uuid::new_v4().simple().to_string().into_bytes(),
    )));
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        effect.dispatch(&streaming_binding(port), req, Some(&credential)),
    )
    .await
    .unwrap();
    assert!(matches!(
        result,
        Err(HttpEffectError::ProviderResponse {
            source: TransportError::ResponseTimeout,
            observation: ProviderResponseObservation {
                status: 200,
                response_bytes: 9
            }
        })
    ));
    assert!(receiver.is_empty());
    server.join().unwrap();
}

mod count_tokens_tests;
