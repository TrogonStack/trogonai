//! A request whose NATS headers do not decode is answered with the exact
//! bytes the per-method handlers always sent. Three methods passed the decode
//! error through `serde_json::Error::custom`, which drops a trailing
//! ` at line 0 column N` from it.

use super::MockClient;
use crate::client::{Incoming, serve};
use crate::nats::ClientMethod;
use agent_client_protocol::v1::schema::{
    CreateTerminalRequest, RequestPermissionRequest, ToolCallUpdate, ToolCallUpdateFields, WriteTextFileRequest,
};
use jsonrpc_nats::RequestId;
use std::time::Duration;
use trogon_nats::MockNatsClient;

async fn reply_body<P: serde::Serialize>(method: ClientMethod, params: &P) -> String {
    let (mut headers, payload) =
        crate::client::test_support::encode_wire_request(method.protocol_method(), RequestId::Number(7), params);
    headers.insert(jsonrpc_nats::HEADER_ERROR_CODE, "bad at line 0 column 1");
    let nats = MockNatsClient::new();
    let request = Incoming {
        session_id: "sess-1",
        headers: &headers,
        payload: &payload,
        reply: Some("_INBOX.probe"),
    };
    serve(&nats, &MockClient::new(), &method, &request, Duration::from_secs(5)).await;
    String::from_utf8(nats.published_payloads()[0].to_vec()).unwrap()
}

#[tokio::test]
async fn request_permission_drops_the_trailing_position() {
    let tool_call = ToolCallUpdate::new("call-1", ToolCallUpdateFields::new());
    let params = RequestPermissionRequest::new("sess-1", tool_call, vec![]);
    assert_eq!(
        reply_body(ClientMethod::SessionRequestPermission, &params).await,
        r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32602,"message":"Invalid request_permission request: invalid Jsonrpc-Error-Code header value: bad"}}"#
    );
}

#[tokio::test]
async fn write_text_file_drops_the_trailing_position() {
    let params = WriteTextFileRequest::new("sess-1", "/tmp/a", "x");
    assert_eq!(
        reply_body(ClientMethod::FsWriteTextFile, &params).await,
        r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32602,"message":"Invalid write_text_file request: Invalid write_text_file request: invalid Jsonrpc-Error-Code header value: bad"}}"#
    );
}

#[tokio::test]
async fn terminal_create_drops_the_trailing_position() {
    let params = CreateTerminalRequest::new("sess-1", "echo");
    assert_eq!(
        reply_body(ClientMethod::TerminalCreate, &params).await,
        r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32602,"message":"Invalid terminal/create request: Invalid terminal/create request: invalid Jsonrpc-Error-Code header value: bad"}}"#
    );
}

#[tokio::test]
async fn kill_terminal_keeps_the_trailing_position() {
    let params = agent_client_protocol::v1::schema::KillTerminalRequest::new("sess-1", "t");
    assert_eq!(
        reply_body(ClientMethod::TerminalKill, &params).await,
        r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32602,"message":"Invalid terminal/kill request: invalid Jsonrpc-Error-Code header value: bad at line 0 column 1"}}"#
    );
}
