use super::*;
use jsonrpc_nats::from_json_value;

fn inbound(raw: &str) -> InboundRequest {
    serde_json::from_str(raw).expect("inbound request parses")
}

#[test]
fn success_and_error_envelopes_decode_as_canonical_jsonrpc() {
    let id = ResponseId::String("abc".to_string());
    let ok = success(&id, &serde_json::json!({ "taskId": "t1" })).expect("result serializes");
    let err = error(&id, jsonrpc_nats::INVALID_PARAMS, "invalid params");

    assert!(from_json_value(&ok).is_ok(), "{ok}");
    assert!(from_json_value(&err).is_ok(), "{err}");
    assert_eq!(ok["jsonrpc"], JSONRPC_VERSION);
    assert_eq!(err["jsonrpc"], JSONRPC_VERSION);
    assert_eq!(err["error"]["code"], jsonrpc_nats::INVALID_PARAMS);
}

#[test]
fn non_canonical_request_id_answers_with_null_rather_than_an_undecodable_envelope() {
    // A float id is neither a JSON-RPC string nor integer id. Echoing it back
    // would produce a response body the shared codec rejects, so the edge
    // answers with the spec's `null`.
    let request = inbound(r#"{"jsonrpc":"2.0","id":1.5,"method":"GetTask"}"#);
    assert_eq!(request.response_id(), ResponseId::Null);

    let envelope = error(&request.response_id(), jsonrpc_nats::INVALID_REQUEST, "nope");
    assert_eq!(envelope["id"], Value::Null);
    assert!(from_json_value(&envelope).is_ok(), "{envelope}");
}

#[test]
fn canonical_request_ids_round_trip_onto_the_response() {
    assert_eq!(
        inbound(r#"{"jsonrpc":"2.0","id":"my-string-id","method":"GetTask"}"#).response_id(),
        ResponseId::String("my-string-id".to_string())
    );
    assert_eq!(
        inbound(r#"{"jsonrpc":"2.0","id":7,"method":"GetTask"}"#).response_id(),
        ResponseId::Number(7)
    );
    assert_eq!(
        inbound(r#"{"jsonrpc":"2.0","method":"GetTask"}"#).response_id(),
        ResponseId::Null
    );
}

#[test]
fn version_gate_accepts_only_jsonrpc_2_0() {
    assert!(inbound(r#"{"jsonrpc":"2.0","id":1,"method":"GetTask"}"#).has_supported_version());
    assert!(!inbound(r#"{"jsonrpc":"1.0","id":1,"method":"GetTask"}"#).has_supported_version());
    assert!(!inbound(r#"{"id":1,"method":"GetTask"}"#).has_supported_version());
    assert!(!inbound(r#"{"jsonrpc":2.0,"id":1,"method":"GetTask"}"#).has_supported_version());
}

#[test]
fn malformed_members_parse_so_the_edge_can_answer_them_itself() {
    // Rejecting these at deserialization would hand the response back to the HTTP
    // layer, which has no id to correlate against and no JSON-RPC envelope to
    // put the failure in.
    assert_eq!(
        inbound(r#"{"jsonrpc":"2.0","id":1,"method":"GetTask"}"#).method(),
        Some("GetTask")
    );
    assert_eq!(inbound(r#"{"jsonrpc":"2.0","id":1}"#).method(), None);
    assert_eq!(inbound(r#"{"jsonrpc":"2.0","id":1,"method":42}"#).method(), None);
    assert_eq!(inbound(r#"{"jsonrpc":"2.0","id":1,"method":null}"#).method(), None);
    assert_eq!(
        inbound(r#"{"jsonrpc":2.0,"id":1,"method":"GetTask"}"#).response_id(),
        ResponseId::Number(1)
    );
}

#[test]
fn omitted_params_read_as_null() {
    assert_eq!(
        inbound(r#"{"jsonrpc":"2.0","id":1,"method":"GetTask"}"#).params(),
        Value::Null
    );
    assert_eq!(
        inbound(r#"{"jsonrpc":"2.0","id":1,"method":"GetTask","params":{"id":"t1"}}"#).params(),
        serde_json::json!({ "id": "t1" })
    );
}

#[test]
fn rest_error_is_a_google_rpc_status_without_an_envelope() {
    let error = RestError::new(jsonrpc_nats::INVALID_PARAMS, "bad id");
    assert_eq!(error.http_status(), StatusCode::BAD_REQUEST);
    let body = serde_json::to_value(error).expect("serializes");
    assert_eq!(
        body,
        serde_json::json!({ "error": { "code": 400, "status": "INVALID_ARGUMENT", "message": "bad id" } })
    );
}

#[test]
fn rest_errors_follow_the_v1_error_code_mapping() {
    // §5.4: each A2A error's HTTP status, and its ErrorInfo reason in details.
    for (code, http, status, reason) in [
        (TASK_NOT_FOUND, 404, "NOT_FOUND", "TASK_NOT_FOUND"),
        (TASK_NOT_CANCELABLE, 400, "FAILED_PRECONDITION", "TASK_NOT_CANCELABLE"),
        (
            PUSH_NOTIFICATION_NOT_SUPPORTED,
            400,
            "FAILED_PRECONDITION",
            "PUSH_NOTIFICATION_NOT_SUPPORTED",
        ),
        (
            UNSUPPORTED_OPERATION,
            400,
            "FAILED_PRECONDITION",
            "UNSUPPORTED_OPERATION",
        ),
        (
            CONTENT_TYPE_NOT_SUPPORTED,
            400,
            "INVALID_ARGUMENT",
            "CONTENT_TYPE_NOT_SUPPORTED",
        ),
        (
            a2a_nats::error::INVALID_AGENT_RESPONSE,
            500,
            "INTERNAL",
            "INVALID_AGENT_RESPONSE",
        ),
        (
            EXTENDED_AGENT_CARD_NOT_CONFIGURED,
            400,
            "FAILED_PRECONDITION",
            "EXTENDED_AGENT_CARD_NOT_CONFIGURED",
        ),
        (
            EXTENSION_SUPPORT_REQUIRED,
            400,
            "FAILED_PRECONDITION",
            "EXTENSION_SUPPORT_REQUIRED",
        ),
        (
            VERSION_NOT_SUPPORTED,
            400,
            "FAILED_PRECONDITION",
            "VERSION_NOT_SUPPORTED",
        ),
    ] {
        let error = RestError::new(code, "m");
        assert_eq!(error.http_status().as_u16(), http, "{reason}");
        let body = serde_json::to_value(error).expect("serializes");
        assert_eq!(body["error"]["code"], http, "{reason}");
        assert_eq!(body["error"]["status"], status, "{reason}");
        assert_eq!(body["error"]["details"][0]["reason"], reason);
        assert_eq!(body["error"]["details"][0]["domain"], "a2a-protocol.org");
    }
    assert_eq!(
        RestError::new(AGENT_UNAVAILABLE, "m").http_status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        RestError::new(jsonrpc_nats::INTERNAL_ERROR, "m").http_status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
}

#[test]
fn jsonrpc_a2a_errors_carry_error_info_data() {
    let envelope = error(&ResponseId::Number(2), TASK_NOT_FOUND, "Task not found");
    assert!(from_json_value(&envelope).is_ok(), "{envelope}");
    assert_eq!(envelope["error"]["data"][0]["reason"], "TASK_NOT_FOUND");
    assert_eq!(
        envelope["error"]["data"][0]["@type"],
        "type.googleapis.com/google.rpc.ErrorInfo"
    );
    let plain = error(&ResponseId::Number(2), jsonrpc_nats::INVALID_PARAMS, "bad");
    assert!(plain["error"].get("data").is_none(), "{plain}");
}
