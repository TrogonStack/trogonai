use async_nats::header::HeaderMap;
use jsonrpc_nats::{Message, RequestId, encode};

pub fn encode_wire_request<Req: serde::Serialize>(method: &str, id: RequestId, params: &Req) -> (HeaderMap, Vec<u8>) {
    let encoded = encode(&Message::Request {
        id,
        method: method.to_string(),
        params: serde_json::to_value(params).unwrap(),
    })
    .unwrap();
    (encoded.headers, encoded.body.to_vec())
}

pub fn encode_wire_notification<Req: serde::Serialize>(method: &str, params: &Req) -> (HeaderMap, Vec<u8>) {
    let encoded = encode(&Message::Notification {
        method: method.to_string(),
        params: serde_json::to_value(params).unwrap(),
    })
    .unwrap();
    (encoded.headers, encoded.body.to_vec())
}

/// A text chunk for `session_id`, as the `CLIENT_OPS` stream delivers it at
/// `sequence` to a consumer's `delivered`th delivery.
pub fn stored_update(
    session_id: &str,
    sequence: u64,
    delivered: u64,
    text: &str,
) -> Result<trogon_nats::jetstream::MockJsMessage, trogon_nats::mocks::MockError> {
    use agent_client_protocol::v1::schema::{ContentBlock, ContentChunk, SessionNotification, SessionUpdate};

    let notification = SessionNotification::new(
        session_id.to_string(),
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(text.to_string()))),
    );
    let (headers, payload) = encode_wire_notification("session/update", &notification);
    Ok(trogon_nats::jetstream::MockJsMessage::new(async_nats::Message {
        subject: format!("acp.v1.session.{session_id}.client.session.update").into(),
        reply: Some(format!("$JS.ACK.ACP_CLIENT_OPS.feed.1.{sequence}.{delivered}.0.0").into()),
        length: payload.len(),
        payload: payload.into(),
        headers: Some(headers),
        status: None,
        description: None,
    }))
}
