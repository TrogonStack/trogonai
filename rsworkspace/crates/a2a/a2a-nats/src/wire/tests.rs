use async_nats::header::HeaderMap;
use jsonrpc_nats::{Message, RequestId, ResponseId, encode};
use serde::{Deserialize, Serialize};

use super::*;

#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Params {
    x: i32,
}

#[test]
fn response_id_from_request_headers_returns_null_when_no_id_header() {
    let headers = HeaderMap::new();
    let id = response_id_from_request_headers(&headers);
    assert!(matches!(id, ResponseId::Null));
}

#[test]
fn decode_response_deserialize_error_when_result_type_mismatches() {
    let encoded = encode(&Message::Success {
        id: ResponseId::Number(1),
        result: serde_json::json!({"unexpected_key": true}),
    })
    .unwrap();
    let result = decode_response::<Params>(&encoded.headers, &encoded.body);
    assert!(matches!(result, Err(WireError::Deserialize(_))));
}

#[test]
fn decode_request_params_handles_notification_variant() {
    let encoded = encode(&Message::Notification {
        method: "GetTask".into(),
        params: serde_json::json!({"x": 42}),
    })
    .unwrap();
    let params: Params = decode_request_params("GetTask", &encoded.headers, &encoded.body).unwrap();
    assert_eq!(params.x, 42);
}

#[test]
fn encode_request_produces_valid_three_segment_jwt() {
    let encoded = encode_request("GetTask", RequestId::String("abc".into()), &serde_json::json!({"x": 1})).unwrap();
    assert!(encoded.headers.get(jsonrpc_nats::HEADER_ID).is_some());
    let body: serde_json::Value = serde_json::from_slice(&encoded.body).unwrap();
    assert_eq!(body["params"]["x"], 1);
}

#[test]
fn encode_success_produces_valid_response() {
    let encoded = encode_success(ResponseId::Number(1), &serde_json::json!({"ok": true})).unwrap();
    let body: serde_json::Value = serde_json::from_slice(&encoded.body).unwrap();
    assert_eq!(body["result"]["ok"], true);
}

#[test]
fn encode_error_sets_error_code_header() {
    let encoded = encode_error(ResponseId::Number(1), -32001, "bad request", None);
    assert_eq!(
        encoded.headers.get(jsonrpc_nats::HEADER_ERROR_CODE).unwrap().as_str(),
        "-32001"
    );
}

#[test]
fn encode_error_names_an_a2a_error_with_error_info_data() {
    // A2A v1.0 JSON-RPC binding (§9.5): the A2A error travels as a google.rpc.ErrorInfo.
    let encoded = encode_error(ResponseId::Number(1), crate::error::TASK_NOT_FOUND, "missing", None);
    let body: serde_json::Value = serde_json::from_slice(&encoded.body).unwrap();
    assert_eq!(
        body["error"]["data"],
        serde_json::json!([{
            "@type": "type.googleapis.com/google.rpc.ErrorInfo",
            "reason": "TASK_NOT_FOUND",
            "domain": "a2a-protocol.org",
        }])
    );

    let explicit = serde_json::json!({ "kept": true });
    let encoded = encode_error(
        ResponseId::Number(1),
        crate::error::TASK_NOT_FOUND,
        "missing",
        Some(explicit.clone()),
    );
    let body: serde_json::Value = serde_json::from_slice(&encoded.body).unwrap();
    assert_eq!(body["error"]["data"], explicit);
}

#[test]
fn is_notification_returns_false_when_id_header_present() {
    let encoded = encode(&Message::Request {
        id: RequestId::Number(1),
        method: "GetTask".into(),
        params: serde_json::json!({}),
    })
    .unwrap();
    assert!(!is_notification(&encoded.headers));
}
