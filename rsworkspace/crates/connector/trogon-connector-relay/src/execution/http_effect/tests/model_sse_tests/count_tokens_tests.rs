use super::*;
use trogonai_proto::connections::types::v1alpha1::{HttpMethod, HttpRequestRestrictions, HttpRequestRule};

const PATH: &str = "/v1/messages/count_tokens";
const HEADERS: &[(&str, &str)] = &[("accept", "application/json"), ("anthropic-version", "2023-06-01")];
const COUNT: &[u8] = br#"{"model":"m","messages":[{"role":"user","content":"hello"}]}"#;

#[tokio::test]
async fn forwards_the_exact_request_and_buffers_the_provider_count() {
    let reply = br#"{"input_tokens":27}"#;
    let mut raw = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        reply.len()
    )
    .into_bytes();
    raw.extend_from_slice(reply);
    let (port, captured, server) = serve_capture(raw);
    let effect = streaming_effect(port, TransportLimits::platform());
    let token = uuid::Uuid::new_v4().simple().to_string();
    let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
        token.as_bytes().to_vec(),
    )));
    let headers = signed_headers(COUNT, HEADERS);
    let req = request("POST", PATH, &headers, COUNT);

    let response = effect
        .dispatch(&streaming_binding(port), req, &credential)
        .await
        .unwrap();
    server.join().unwrap();

    assert_eq!(response.status(), 200);
    assert_eq!(response.body(), reply);
    assert_eq!(response.streamed_bytes, None);
    let sent = captured.recv().unwrap();
    assert!(sent.ends_with(COUNT));
    let head = std::str::from_utf8(&sent[..sent.len() - COUNT.len()]).unwrap();
    assert!(head.starts_with("POST /v1/messages/count_tokens HTTP/1.1\r\n"));
    assert!(head.contains(&format!("authorization: Bearer {token}\r\n")));
    assert!(head.contains("anthropic-version: 2023-06-01\r\n"));
    assert!(head.contains("accept: application/json\r\n"));
    assert!(head.contains("content-type: application/json\r\n"));
    assert!(!head.contains("trogon-connection-context"));
    assert!(!head.contains("signature:"));
}

#[test]
fn accepts_only_finite_messages_count_requests_with_the_signed_version() {
    let binding = streaming_binding(9);
    let effect = streaming_effect(9, TransportLimits::platform());
    let headers = signed_headers(COUNT, HEADERS);
    let valid = request("POST", PATH, &headers, COUNT);
    assert!(effect.prepare_request(&binding, &valid).is_ok());
    let (sender, _receiver) = channel(1);
    assert!(
        effect
            .prepare_request(&binding, &valid.with_stream_sender(&sender))
            .is_err()
    );
    let restrictions = HttpRequestRestrictions {
        rules: vec![HttpRequestRule {
            host: binding.binding().upstream.clone(),
            methods: vec![HttpMethod::HTTP_METHOD_POST.into()],
            path_prefix: "/v1/responses".to_owned(),
        }],
    };
    let restricted = binding.clone().with_restrictions(vec![restrictions]);
    assert!(
        effect
            .prepare_request(&restricted, &request("POST", PATH, &headers, COUNT))
            .is_err()
    );
    for (method, path, extra) in [
        ("PUT", PATH, HEADERS),
        ("POST", "/v1/messages/count_tokens?x=y", HEADERS),
        ("POST", "/v1/messages", HEADERS),
        ("POST", "/v1/responses/count_tokens", HEADERS),
        ("POST", PATH, &HEADERS[..1]),
        ("POST", PATH, &HEADERS[1..]),
        (
            "POST",
            PATH,
            &[("accept", "text/event-stream"), ("anthropic-version", "2023-06-01")],
        ),
        (
            "POST",
            PATH,
            &[("accept", "application/json"), ("anthropic-version", "2000-01-01")],
        ),
    ] {
        let signed = signed_headers(COUNT, extra);
        let req = request(method, path, &signed, COUNT);
        assert!(effect.prepare_request(&binding, &req).is_err());
    }
    let mut headers = headers;
    headers.retain(|(name, _)| name != "content-type");
    headers.push(("content-type".to_owned(), "text/plain".to_owned()));
    assert!(
        effect
            .prepare_request(&binding, &request("POST", PATH, &headers, COUNT))
            .is_err()
    );
}

#[test]
fn counts_only_one_bounded_nonblank_user_text_and_no_extra_fields() {
    let binding = streaming_binding(9);
    let effect = streaming_effect(9, TransportLimits::platform());
    let accepts = |body: &[u8]| {
        let signed = signed_headers(body, HEADERS);
        effect
            .prepare_request(&binding, &request("POST", PATH, &signed, body))
            .is_ok()
    };
    for body in [
        r#"["m",[{"role":"user","content":"x"}]]"#,
        r#"{"model":"m","messages":[["user","x"]]}"#,
        r#"{"model":"m","messages":[]}"#,
        r#"{"model":"m","messages":[{"role":"user","content":"a"},{"role":"user","content":"b"}]}"#,
        r#"{"model":"m","messages":[{"role":"assistant","content":"x"}]}"#,
        r#"{"model":"m","messages":[{"role":"user","content":[]}]}"#,
        r#"{"model":"m","messages":[{"role":"user","content":""}]}"#,
        r#"{"model":"m","messages":[{"role":"user","content":"  \n"}]}"#,
        r#"{"model":"  ","messages":[{"role":"user","content":"x"}]}"#,
        r#"{"model":"m","messages":[{"role":"user","content":"x","extra":true}]}"#,
        r#"{"model":"m","messages":[{"role":"user","content":"x","content":"y"}]}"#,
        r#"{"model":"m","model":"x","messages":[{"role":"user","content":"x"}]}"#,
        r#"{"model":"m","messages":[{"role":"user","content":"x"}],"stream":false}"#,
    ] {
        assert!(!accepts(body.as_bytes()));
    }
    let with_text = |text: &str| {
        serde_json::to_vec(&serde_json::json!({
            "model": "m", "messages": [{"role":"user", "content":text}]
        }))
        .unwrap()
    };
    assert!(accepts(&with_text("x")));
    let max = "é".repeat(1536);
    assert!(accepts(&with_text(&max)));
    assert!(!accepts(&with_text(&format!("{max}x"))));
}

#[tokio::test]
async fn refuses_an_event_stream_for_a_token_count() {
    let raw = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 9\r\n\r\ndata: x\n\n";
    let (port, _captured, server) = serve_capture(raw.to_vec());
    let effect = streaming_effect(port, TransportLimits::platform());
    let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
        uuid::Uuid::new_v4().simple().to_string().into_bytes(),
    )));
    let headers = signed_headers(COUNT, HEADERS);
    let req = request("POST", PATH, &headers, COUNT);
    let result = effect.dispatch(&streaming_binding(port), req, &credential).await;
    assert!(matches!(
        result,
        Err(HttpEffectError::ProviderResponse {
            source: TransportError::ResponseUnsupported,
            ..
        })
    ));
    server.join().unwrap();
}
