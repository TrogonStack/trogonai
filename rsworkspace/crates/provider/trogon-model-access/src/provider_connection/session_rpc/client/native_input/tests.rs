use super::*;
use axum::http::{HeaderValue, Request};

const AUTHORITY: &str = "127.0.0.1:9000";
const MINIMAL: &str = r#"{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"hi"}]}"#;
const RICH: &str = r#" {
    "system": [{"type":"text","text":"Help me"}],
    "model": "claude-sonnet-4-6",
    "metadata": {"user_id":"fixture"},
    "messages": [
        {"role":"user","content":[{"type":"image","source":{"type":"url","url":"https://example.org/image"}}]},
        {"role":"assistant","content":[{"type":"tool_use","id":"call","name":"read","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"call","content":"hello"}]}
    ],
    "tools": [{"name":"read","input_schema":{"type":"object"}}],
    "thinking": {"type":"enabled","budget_tokens":1024},
    "future_option": {"unicode":"\u263a","number":1.00}
}
"#;

fn parts(path: &str) -> Parts {
    Request::post(path)
        .header("host", AUTHORITY)
        .header("content-type", "application/json")
        .header("anthropic-version", "2023-06-01")
        .body(())
        .unwrap()
        .into_parts()
        .0
}

fn rejects(parts: &Parts, text: &'static str) {
    assert!(matches!(
        parse(parts, AUTHORITY, Bytes::from_static(text.as_bytes())),
        Err(StatusCode::BAD_REQUEST)
    ));
}

#[test]
fn rich_payloads_keep_native_bytes_and_beta_options_on_both_paths() {
    for path in [MESSAGES, COUNT] {
        let mut request = parts(&format!("{path}?beta=true"));
        let capabilities = "tools-2025-01-01, future_feature-2.0";
        request
            .headers
            .insert("anthropic-beta", HeaderValue::from_static(capabilities));
        let parsed = parse(&request, AUTHORITY, Bytes::from_static(RICH.as_bytes())).unwrap();
        assert_eq!(parsed.count, path == COUNT);
        assert_eq!(parsed.model, "claude-sonnet-4-6");
        assert_eq!(parsed.body, RICH.as_bytes());
        assert!(!parsed.stream);
        assert!(parsed.beta_query);
        assert_eq!(parsed.beta.as_deref(), Some(capabilities));
    }
}

#[test]
fn only_generation_allows_an_explicit_boolean_stream() {
    let fields = RICH.trim_start().strip_prefix('{').unwrap();
    for stream in [false, true] {
        let body = format!(r#"{{"max_tokens":8000,"stream":{stream},{fields}"#);
        let parsed = parse(&parts(MESSAGES), AUTHORITY, Bytes::copy_from_slice(body.as_bytes())).unwrap();
        assert_eq!(parsed.stream, stream);
        assert!(!parsed.beta_query);
        assert!(parsed.beta.is_none());
        assert_eq!(parsed.body, body.as_bytes());
        assert!(parse(&parts(COUNT), AUTHORITY, Bytes::from(body)).is_err());
    }
}

#[test]
fn malformed_or_ambiguous_envelopes_are_rejected() {
    for text in [
        r#"["claude",[{}],true]"#,
        r#"{"model":"m","messages":[]}"#,
        r#"{"model":"  ","messages":[{}]}"#,
        r#"{"messages":[{}]}"#,
        r#"{"model":"m","messages":{}}"#,
        r#"{"model":"m","messages":[{}],"stream":null}"#,
        r#"{"model":"m","messages":[{}],"stream":"true"}"#,
        r#"{"model":"m","messages":[{}],"mo\u0064el":"n"}"#,
        r#"{"model":"m","messages":[{"role":"user","role":"assistant"}]}"#,
        r#"{"model":"m","messages":[{}]}{}"#,
    ] {
        rejects(&parts(MESSAGES), text);
    }
}

#[test]
fn only_the_numeric_local_authority_and_exact_beta_query_are_valid() {
    for target in [
        "http://127.0.0.1:9000/v1/messages",
        "/v1/messages?beta=true&beta=true",
        "/v1/messages?beta=false",
        "/v1/messages?",
        "/v1/messages/count_tokens?target=elsewhere",
        "/v1/responses",
        "/v1/messages/",
    ] {
        rejects(&parts(target), MINIMAL);
    }
    let mut request = parts(MESSAGES);
    request
        .headers
        .insert("host", HeaderValue::from_static("localhost:9000"));
    rejects(&request, MINIMAL);
}

#[test]
fn rejects_unsafe_headers_and_ambiguous_beta_capabilities() {
    for name in [
        "cookie",
        "origin",
        "x-api-key",
        "proxy-authorization",
        "content-encoding",
        "forwarded",
        "x-forwarded-host",
        "sec-fetch-site",
        "host",
        "anthropic-version",
        "content-type",
    ] {
        let mut request = parts(MESSAGES);
        request.headers.append(name, HeaderValue::from_static("invalid"));
        rejects(&request, MINIMAL);
    }
    let mut request = parts(MESSAGES);
    for value in ["", "first,,second", "a, ", "bad value", "a/b", &"a".repeat(4097)] {
        request
            .headers
            .insert("anthropic-beta", HeaderValue::from_str(value).unwrap());
        rejects(&request, MINIMAL);
    }
    request
        .headers
        .insert("anthropic-beta", HeaderValue::from_static("one"));
    request
        .headers
        .append("anthropic-beta", HeaderValue::from_static("two"));
    rejects(&request, MINIMAL);
}

#[test]
fn responses_accepts_strict_stream_requests_only_and_preserves_the_wire_body() {
    let body = r#" {"model":"gpt-6.3-astra", "stream":true, "store":false, "input":"hello", "future":1.00} "#;
    let mut req = parts(RESPONSES);
    rejects(&req, body);
    req.headers.remove("anthropic-version");
    let parsed = parse(&req, AUTHORITY, Bytes::from_static(body.as_bytes())).unwrap();
    assert_eq!(parsed.protocol, PersonalProtocol::Responses);
    assert_eq!(parsed.body, body.as_bytes());
    assert_eq!(parsed.model, "gpt-6.3-astra");
    assert!(parsed.stream && !parsed.count && !parsed.beta_query && parsed.beta.is_none());
    for invalid in [
        r#"{"model":"m","input":"test"}"#,
        r#"{"model":"m","stream":false}"#,
        r#"{"model":"m","stream":null}"#,
        r#"{"model":"m","stream":true,"mo\u0064el":"n"}"#,
        r#"{"stream":true,"model":""}"#,
    ] {
        rejects(&req, invalid);
    }
    req.headers.insert("anthropic-beta", HeaderValue::from_static("flag"));
    rejects(&req, body);
    req.headers.remove("anthropic-beta");
    req.uri = "/v1/responses?beta=true".parse().unwrap();
    rejects(&req, body);
}

#[test]
fn native_responses_model_requires_an_unambiguous_streaming_envelope() {
    let body = br#" { "model": "gpt-6.3-astra", "stream":true, "input":"hello", "future":1.00 } "#;
    assert_eq!(native_responses_model(body).as_deref(), Some("gpt-6.3-astra"));
    for invalid in [
        r#"["gpt-6",true]"#,
        r#"{"model":"gpt-6","stream":false}"#,
        r#"{"model":"gpt-6","stream":"true"}"#,
        r#"{"model":"gpt-6","stream":true,"mo\u0064el":"gpt-6"}"#,
        r#"{"model":"gpt-6","stream":true,"metadata":{"first":1,"first":2}}"#,
        r#"{"model":"gpt 6","stream":true}"#,
        r#"{"model":"gpt-6","stream":true}{}"#,
    ] {
        assert!(native_responses_model(invalid.as_bytes()).is_none());
    }
    let mut oversized = body.to_vec();
    oversized.resize(
        trogon_connector_relay::TransportLimits::platform().max_request_content + 1,
        b' ',
    );
    assert!(native_responses_model(&oversized).is_none());
}
