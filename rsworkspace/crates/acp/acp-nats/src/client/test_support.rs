use agent_client_protocol::v1::schema::{ContentBlock, ContentChunk, SessionNotification, SessionUpdate};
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

/// A client notification for `session_id`, as the `CLIENT_OPS` stream
/// delivers it at `sequence` to a consumer's `delivered`th delivery.
/// `terminal` is the subject's method part, such as `session.update`.
pub fn stored_notification<P: serde::Serialize>(
    session_id: &str,
    terminal: &str,
    method: &str,
    params: &P,
    sequence: u64,
    delivered: u64,
) -> Result<trogon_nats::jetstream::MockJsMessage, trogon_nats::mocks::MockError> {
    let (headers, payload) = encode_wire_notification(method, params);
    Ok(trogon_nats::jetstream::MockJsMessage::new(async_nats::Message {
        subject: format!("acp.v1.session.{session_id}.client.{terminal}").into(),
        reply: Some(format!("$JS.ACK.ACP_CLIENT_OPS.feed.1.{sequence}.{delivered}.0.0").into()),
        length: payload.len(),
        payload: payload.into(),
        headers: Some(headers),
        status: None,
        description: None,
    }))
}

/// A text chunk for `session_id`, stored as [`stored_notification`] describes.
pub fn stored_update(
    session_id: &str,
    sequence: u64,
    delivered: u64,
    text: &str,
) -> Result<trogon_nats::jetstream::MockJsMessage, trogon_nats::mocks::MockError> {
    let notification = SessionNotification::new(
        session_id.to_string(),
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(text.to_string()))),
    );
    stored_notification(
        session_id,
        "session.update",
        "session/update",
        &notification,
        sequence,
        delivered,
    )
}

/// The answer the agent receives for one request: served as the proxy
/// serves it on that method's subject, then decoded from the published reply.
pub async fn answer_of<Res: serde::de::DeserializeOwned, C: crate::ClientHandler + Sync>(
    method: crate::nats::ClientMethod,
    headers: &HeaderMap,
    payload: &[u8],
    client: &C,
    session_id: &str,
    operation_timeout: std::time::Duration,
) -> agent_client_protocol::Result<Res> {
    let nats = trogon_nats::MockNatsClient::new();
    let reply = Some("_INBOX.answer");
    let request = super::Incoming {
        session_id,
        headers,
        payload,
        reply,
    };
    super::serve(&nats, client, &method, &request, operation_timeout).await;
    assert_eq!(
        nats.published_messages(),
        ["_INBOX.answer"],
        "a request is answered once"
    );
    let (headers, payload) = (&nats.published_headers()[0], &nats.published_payloads()[0]);
    crate::wire::decode_response(headers, payload).unwrap()
}

/// A client that answers every request with the one error it was given.
pub struct RejectingClient(pub agent_client_protocol::Error);

impl RejectingClient {
    pub fn new(code: agent_client_protocol::ErrorCode, message: &str) -> Self {
        Self(agent_client_protocol::Error::new(code, message))
    }
}

#[async_trait::async_trait]
impl crate::ClientHandler for RejectingClient {
    async fn request_permission(
        &self,
        _: agent_client_protocol::v1::schema::RequestPermissionRequest,
    ) -> agent_client_protocol::Result<agent_client_protocol::v1::schema::RequestPermissionResponse> {
        Err(self.0.clone())
    }

    async fn session_notification(&self, _: SessionNotification) -> agent_client_protocol::Result<()> {
        Err(self.0.clone())
    }

    async fn read_text_file(
        &self,
        _: agent_client_protocol::v1::schema::ReadTextFileRequest,
    ) -> agent_client_protocol::Result<agent_client_protocol::v1::schema::ReadTextFileResponse> {
        Err(self.0.clone())
    }

    async fn write_text_file(
        &self,
        _: agent_client_protocol::v1::schema::WriteTextFileRequest,
    ) -> agent_client_protocol::Result<agent_client_protocol::v1::schema::WriteTextFileResponse> {
        Err(self.0.clone())
    }

    async fn create_terminal(
        &self,
        _: agent_client_protocol::v1::schema::CreateTerminalRequest,
    ) -> agent_client_protocol::Result<agent_client_protocol::v1::schema::CreateTerminalResponse> {
        Err(self.0.clone())
    }

    async fn release_terminal(
        &self,
        _: agent_client_protocol::v1::schema::ReleaseTerminalRequest,
    ) -> agent_client_protocol::Result<agent_client_protocol::v1::schema::ReleaseTerminalResponse> {
        Err(self.0.clone())
    }

    async fn wait_for_terminal_exit(
        &self,
        _: agent_client_protocol::v1::schema::WaitForTerminalExitRequest,
    ) -> agent_client_protocol::Result<agent_client_protocol::v1::schema::WaitForTerminalExitResponse> {
        Err(self.0.clone())
    }

    async fn kill_terminal(
        &self,
        _: agent_client_protocol::v1::schema::KillTerminalRequest,
    ) -> agent_client_protocol::Result<agent_client_protocol::v1::schema::KillTerminalResponse> {
        Err(self.0.clone())
    }

    async fn ext_method(
        &self,
        _: agent_client_protocol::v1::schema::ExtRequest,
    ) -> agent_client_protocol::Result<agent_client_protocol::v1::schema::ExtResponse> {
        Err(self.0.clone())
    }

    async fn elicitation_create(
        &self,
        _: agent_client_protocol::v1::schema::CreateElicitationRequest,
    ) -> agent_client_protocol::Result<agent_client_protocol::v1::schema::CreateElicitationResponse> {
        Err(self.0.clone())
    }
}
