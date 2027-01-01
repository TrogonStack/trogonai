use super::*;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    HttpMethod, HttpRequestRestrictions, HttpRequestRule,
};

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
        .dispatch(&streaming_binding(port), req, Some(&credential))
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
        ("POST", "/v1/messages?beta=false", HEADERS),
        ("POST", "/v1/messages?beta=true&extra=true", HEADERS),
        ("POST", "/v1/messages/count_tokens?beta=true?beta=true", HEADERS),
        ("POST", "/v1/responses?beta=true", HEADERS),
        ("POST", "/v1/responses", HEADERS),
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
fn validates_transport_fields_without_projecting_the_native_message_format() {
    let binding = streaming_binding(9);
    let effect = streaming_effect(9, TransportLimits::platform());
    let accepts = |path: &str, body: &[u8], headers: &[(&str, &str)]| {
        let signed = signed_headers(body, headers);
        effect
            .prepare_request(&binding, &request("POST", path, &signed, body))
            .is_ok()
    };
    for path in [PATH, "/v1/messages"] {
        for body in [
            r#"["m",[{"role":"user","content":"x"}]]"#,
            r#"{"model":"m","messages":[]}"#,
            r#"{"model":"m","messages":{}}"#,
            r#"{"model":"m"}"#,
            r#"{"messages":[{}]}"#,
            r#"{"model":" ","messages":[{}]}"#,
            r#"{"model":"m","model":"x","messages":[{}]}"#,
            r#"{"model":"m","messages":[{}],"messages":[{}]}"#,
            r#"{"model":"m","messages":[{}],"stream":true}"#,
            r#"{"model":"m","messages":[{}],"stream":null}"#,
            r#"{"model":"m","messages":[{}],"stream":1}"#,
            r#"{"model":"m","messages":[{}],"stream":false,"stream":false}"#,
            r#"{"model":"m","messages":[{}]}{}"#,
        ] {
            assert!(!accepts(path, body.as_bytes(), HEADERS));
        }
        for beta in ["", "alpha,,beta", "a b", "feature/unknown", &"a".repeat(4097)] {
            let mut headers = HEADERS.to_vec();
            headers.push(("anthropic-beta", beta));
            assert!(!accepts(path, COUNT, &headers));
        }
        assert!(accepts(path, COUNT, HEADERS));
    }

    let finite = br#"{"model":"m","messages":[{"role":"user","content":"x"}],"stream":false}"#;
    assert!(!accepts(PATH, finite, HEADERS));
    assert!(accepts("/v1/messages", finite, HEADERS));
}

#[tokio::test]
async fn preserves_extended_messages_and_usage_for_finite_generation_and_counting() {
    let native = br#"{
        "model": "claude-sonnet-4-6",
        "system": [{"type":"text","text":"answer briefly"}],
        "tools": [{"name":"lookup","input_schema":{"type":"object"}}],
        "messages": [
          {"role":"user","content":"check"},
          {"role":"assistant","content":[{"type":"tool_use","id":"tool_1","name":"lookup","input":{}}]},
          {"role":"user","content":[{"type":"tool_result","tool_use_id":"tool_1","content":"ok"}]}
        ],
        "future_field":{"preserve":1.00}
    }"#;
    for (path, reply) in [
        (
            "/v1/messages/count_tokens?beta=true",
            r#"{"input_tokens":72,"unrecognized":true}"#,
        ),
        (
            "/v1/messages?beta=true",
            r#"{"content":[{"type":"thinking","thinking":"ok"}],"usage":{"input_tokens":72}}"#,
        ),
    ] {
        let raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}",
            reply.len()
        );
        let (port, captured, server) = serve_capture(raw.into_bytes());
        let effect = streaming_effect(port, TransportLimits::platform());
        let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
            uuid::Uuid::new_v4().simple().to_string().into_bytes(),
        )));
        let mut extra = HEADERS.to_vec();
        extra.push(("anthropic-beta", "tools-2024-05-16, custom_v2.0"));
        let headers = signed_headers(native, &extra);
        let req = request("POST", path, &headers, native);
        let result = effect
            .dispatch(&streaming_binding(port), req, Some(&credential))
            .await
            .unwrap();
        server.join().unwrap();
        assert_eq!(result.status(), 200);
        assert_eq!(result.body(), reply.as_bytes());
        assert_eq!(result.streamed_bytes, None);
        let sent = captured.recv().unwrap();
        assert!(sent.starts_with(format!("POST {path} HTTP/1.1\r\n").as_bytes()));
        assert!(find_subslice(&sent, b"anthropic-beta: tools-2024-05-16, custom_v2.0\r\n").is_some());
        assert!(sent.ends_with(native));
    }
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
    let result = effect.dispatch(&streaming_binding(port), req, Some(&credential)).await;
    assert!(matches!(
        result,
        Err(HttpEffectError::ProviderResponse {
            source: TransportError::ResponseUnsupported,
            ..
        })
    ));
    server.join().unwrap();
}

#[test]
fn model_gateway_checks_exact_paths_before_credential_injection() {
    let effect = streaming_effect(9, TransportLimits::platform());
    let binding = streaming_binding(9).with_model_grant(1);
    let allowed = |path: &str| {
        binding.clone().with_restrictions(vec![HttpRequestRestrictions {
            rules: vec![HttpRequestRule {
                host: binding.binding().upstream.clone(),
                methods: vec![HttpMethod::Post.into()],
                path_prefix: path.to_owned(),
            }],
        }])
    };
    let headers = signed_headers(COUNT, HEADERS);
    let count = request("POST", PATH, &headers, COUNT);
    assert!(effect.prepare_request(&binding, &count).is_err());
    assert!(effect.prepare_request(&allowed("/v1/messages"), &count).is_err());
    let prepared = effect.prepare_request(&allowed(PATH), &count).unwrap();
    let material = Zeroizing::new(uuid::Uuid::new_v4().simple().to_string().into_bytes());
    let static_key = credential(CredentialMaterial::ApiKey(material.clone()));
    let access = credential(CredentialMaterial::AccessCredential(material));
    assert!(matches!(
        effect.inject_credential(&allowed(PATH), &prepared, &static_key),
        Err(HttpEffectError::CredentialPlacement)
    ));
    assert!(effect.inject_credential(&allowed(PATH), &prepared, &access).is_ok());
    let (sender, _receiver) = channel(1);
    let headers = signed_headers(BODY, ACCEPT);
    let messages = request("POST", "/v1/messages?beta=true", &headers, BODY).with_stream_sender(&sender);
    assert!(effect.prepare_request(&allowed("/v1/messages"), &messages).is_ok());
    assert!(effect.prepare_request(&allowed(PATH), &messages).is_err());
    let responses = allowed("/v1/responses");
    let misplaced = request("POST", "/v1/responses", &headers, BODY).with_stream_sender(&sender);
    let body = br#"{"model":"gpt-6","input":"hello","stream":true}"#;
    let sse = signed_headers(body, &[("Accept", "text/event-stream")]);
    let valid = request("POST", "/v1/responses", &sse, body).with_stream_sender(&sender);
    assert!(effect.prepare_request(&allowed("/v1/messages"), &valid).is_err());
    let prepared = effect.prepare_request(&responses, &valid).unwrap();
    assert!(effect.inject_credential(&responses, &prepared, &access).is_ok());
    assert!(matches!(
        effect.prepare_request(&responses, &misplaced),
        Err(HttpEffectError::Transport(TransportError::RestrictionDenied))
    ));
    for (name, value) in [
        ("Anthropic-Version", "2023-06-01"),
        ("anthropic-beta", "tools-2024-05-16"),
        ("x-other", "extension"),
    ] {
        let headers = signed_headers(body, &[("accept", "text/event-stream"), (name, value)]);
        let mixed = request("POST", "/v1/responses", &headers, body).with_stream_sender(&sender);
        assert!(matches!(
            effect.prepare_request(&responses, &mixed),
            Err(HttpEffectError::Transport(TransportError::RestrictionDenied))
        ));
    }
}

#[test]
fn discovery_requires_a_separate_exact_get_grant_and_no_body_query_or_stream() {
    let effect = streaming_effect(9, TransportLimits::platform());
    let binding = streaming_binding(9);
    let grant = |method: HttpMethod, path: &str| {
        binding
            .clone()
            .with_model_grant(1)
            .with_restrictions(vec![HttpRequestRestrictions {
                rules: vec![HttpRequestRule {
                    host: binding.binding().upstream.clone(),
                    methods: vec![method.into()],
                    path_prefix: path.into(),
                }],
            }])
    };
    let json = &[("accept", "application/json")];
    let headers = signed_headers(&[], json);
    let discovery = grant(HttpMethod::Get, "/v1/models");
    let inference = grant(HttpMethod::Post, "/v1/messages");
    let get = request("GET", "/v1/models", &headers, &[]);
    assert!(effect.prepare_request(&discovery, &get).is_ok());
    assert!(effect.prepare_request(&inference, &get).is_err());
    assert!(effect.prepare_request(&binding, &get).is_err());
    let (sender, _receiver) = channel(1);
    assert!(
        effect
            .prepare_request(&discovery, &get.with_stream_sender(&sender))
            .is_err()
    );
    let post_headers = signed_headers(BODY, ACCEPT);
    let post = request("POST", "/v1/messages", &post_headers, BODY).with_stream_sender(&sender);
    assert!(effect.prepare_request(&inference, &post).is_ok());
    assert!(effect.prepare_request(&discovery, &post).is_err());
    for (method, path, body) in [
        ("GET", "/v1/models?extra=true", &[][..]),
        ("GET", "/v1/models/other", &[]),
        ("GET", "/v1/models", BODY),
        ("POST", "/v1/models", BODY),
        ("HEAD", "/v1/models", &[]),
    ] {
        let headers = signed_headers(body, json);
        assert!(
            effect
                .prepare_request(&discovery, &request(method, path, &headers, body))
                .is_err()
        );
    }
}
