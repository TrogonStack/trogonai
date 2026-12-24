use super::*;
use axum::body::Bytes;
use futures_util::{StreamExt as _, stream};
use trogon_connector_relay::TransportLimits;
use trogonai_harness_host::http::HttpError;

const BETA: &str = "first-feature, second-feature";
const NATIVE: &[u8] = br#" {
    "system": "follow the instructions", "model": "claude-sonnet-4-6",
    "messages":[{"role":"user","content":"open file"},
                {"role":"assistant","content":[{"type":"tool_use","name":"read","input":{},"id":"call"}]},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"call","content":"done"}]}],
    "tools":[{"name":"read","input_schema":{"type":"object"}}]
}"#;

fn native(count: bool, streaming: bool) -> NativeRequest {
    let mut body = NATIVE.to_vec();
    if !count {
        body.pop();
        body.extend_from_slice(br#","max_tokens":128"#);
        if streaming {
            body.extend_from_slice(br#","stream":true"#);
        }
        body.push(b'}');
    }
    NativeRequest {
        protocol: PersonalProtocol::Messages,
        model: CLAUDE.into(),
        body,
        stream: streaming,
        count,
        beta_query: true,
        beta: Some(BETA.into()),
    }
}

#[tokio::test]
async fn signs_original_bytes_beta_and_target_for_native_calls() {
    let finite = br#" { "content": [{"type":"tool_use","input":{}}], "stop_reason":"tool_use" } "#;
    let count = br#" { "input_tokens": 71, "extension": true } "#;
    let sse = b": heartbeat\r\n\r\nevent: content_block_delta\ndata: {\"delta\":{\"type\":\"input_json_delta\"}}\n\n";
    for (request, path, output) in [
        (native(true, false), "/v1/messages/count_tokens", count.as_slice()),
        (native(false, false), "/v1/messages", finite.as_slice()),
        (native(false, true), "/v1/messages", sse.as_slice()),
    ] {
        let (relay, key, mut received) = setup(Some(RelayFetchResponse::new(200, headers(), output.to_vec())));
        let id = Uuid::new_v4();
        let body = request.body.clone();
        let streaming = request.stream;
        match relay.native(id, request).await.unwrap() {
            NativeReply::Finite {
                status,
                content_type,
                body,
            } => {
                assert!(!streaming);
                assert_eq!(status, 200);
                assert_eq!(content_type, "application/json");
                assert_eq!(body, output);
            }
            NativeReply::Stream(mut bytes) => {
                assert!(streaming);
                assert_eq!(bytes.next().await.unwrap().unwrap().as_ref(), output);
                assert!(bytes.next().await.is_none());
            }
        }
        let signed = received.try_recv().unwrap();
        assert!(received.is_empty());
        assert_eq!(signed.url(), format!("{ORIGIN}/v1/connection-proxy{path}?beta=true"));
        assert_eq!(signed.body(), body);
        let header = |name: &str| {
            signed
                .headers()
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        assert!(header("authorization").is_none());
        assert_eq!(header("anthropic-version"), Some("2023-06-01"));
        assert_eq!(header("anthropic-beta"), Some(BETA));
        assert_eq!(
            header("accept"),
            Some(if streaming {
                "text/event-stream"
            } else {
                "application/json"
            })
        );
        assert!(header("signature-input").unwrap().contains("\"anthropic-beta\""));
        let mut binding = binding();
        binding.transport_profile = HttpTransportProfile::ModelSseHttpsV1.into();
        assert_admitted(&signed, binding, &key, relay.expires_at, id).await;
    }
}

#[tokio::test]
async fn rejects_invalid_native_calls_and_never_retries_ambiguous_results() {
    let (relay, _, mut received) = setup(None);
    let id = Uuid::new_v4();
    let mut oversized = native(false, true);
    oversized
        .body
        .resize(TransportLimits::platform().max_request_content + 1, b' ');
    for (id, request) in [
        (Uuid::nil(), native(false, false)),
        (id, native(true, true)),
        (id, oversized),
    ] {
        assert!(matches!(relay.native(id, request).await, Err(RelayError::Request)));
    }
    assert!(received.is_empty());
    let mut request = native(false, false);
    request.beta = None;
    request.beta_query = false;
    assert!(matches!(
        relay.native(id, request).await,
        Err(RelayError::OutcomeUnknown)
    ));
    let signed = received.try_recv().unwrap();
    assert_eq!(signed.url(), format!("{ORIGIN}/v1/connection-proxy/v1/messages"));
    assert!(signed.headers().iter().all(|(name, _)| name != "anthropic-beta"));
    assert!(received.is_empty());
}

#[tokio::test]
async fn native_json_requires_confirmed_upstream_and_a_complete_document() {
    for reply in [
        RelayFetchResponse::new(200, vec![], MESSAGE_REPLY.as_bytes().to_vec()),
        RelayFetchResponse::new(502, headers(), MESSAGE_REPLY.as_bytes().to_vec()),
        RelayFetchResponse::new(200, headers(), b"{".to_vec()),
        RelayFetchResponse::new(200, headers(), vec![b' '; constants::MAX_RESPONSE_BYTES + 1]),
    ] {
        let (relay, _, received) = setup(Some(reply));
        assert!(matches!(
            relay.native(Uuid::new_v4(), native(false, false)).await,
            Err(RelayError::Response)
        ));
        assert_eq!(received.len(), 1);
    }
}

#[tokio::test]
async fn native_stream_enforces_aggregate_budget_and_expiry_even_on_ready_chunks() {
    let body = || {
        Box::pin(stream::iter([
            Ok(Bytes::from_static(b": hello\n\n")),
            Ok(Bytes::from(vec![
                b'x';
                TransportLimits::platform().max_response_content
            ])),
        ])) as ResponseBody
    };
    let deadline = Instant::now() + MAX_LIFETIME;
    let mut expired = transport::native_stream(body(), deadline, UNIX_EPOCH);
    assert!(matches!(expired.next().await, Some(Err(HttpError::Timeout))));
    assert!(expired.next().await.is_none());
    let mut limited = transport::native_stream(body(), deadline, SystemTime::now() + MAX_LIFETIME);
    assert_eq!(limited.next().await.unwrap().unwrap().as_ref(), b": hello\n\n");
    assert!(matches!(
        limited.next().await,
        Some(Err(HttpError::Transport {
            possibly_delivered: true,
            ..
        }))
    ));
    assert!(limited.next().await.is_none());
}
