use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc::{Receiver, channel};

const BODY: &[u8] = br#"{"model":"m","messages":[{"role":"user","content":"hello"}],"stream":true}"#;
const ACCEPT: &[(&str, &str)] = &[("accept", "text/event-stream"), ("anthropic-version", "2023-06-01")];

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
        effect
            .prepare_request(&binding_sse.clone().with_workload(true), &valid)
            .is_err()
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
    let (_, result) = tokio::join!(serve, effect.dispatch(&binding, req, &credential));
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
        let result = effect.dispatch(&streaming_binding(port), req, &credential).await;
        assert!(matches!(result, Err(HttpEffectError::ProviderResponse { .. })));
        assert!(receiver.is_empty());
        server.join().unwrap();
    }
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
    let _occupied = sender.reserve().await.unwrap();
    let headers = signed_headers(BODY, &ACCEPT[..1]);
    let req = request("POST", "/v1/responses", &headers, BODY).with_stream_sender(&sender);
    let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
        uuid::Uuid::new_v4().simple().to_string().into_bytes(),
    )));
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        effect.dispatch(&streaming_binding(port), req, &credential),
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
