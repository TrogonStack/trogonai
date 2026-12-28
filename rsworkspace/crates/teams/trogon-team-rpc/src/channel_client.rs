use grpc_nats_micro::ContentType;
use trogon_peer_nats::{
    PeerAccount, PeerIngress, PeerIngressError, PeerPrincipal, PeerRequester, PeerRequesterConfig, PeerRpcClientError,
};
use trogonai_proto::teams::{
    AdvanceReaderCursorRequest, AdvanceReaderCursorResponse, JoinChannelRequest, JoinChannelResponse,
    LeaveChannelRequest, LeaveChannelResponse, PostToChannelRequest, PostToChannelResponse, ReadChannelRequest,
    ReadChannelResponse,
};

use crate::constants::{TEAM_CHANNEL_AGENT_METHODS, TEAM_CHANNEL_SERVICE_NAME};

/// Additional publish grants for an enrolled Agent. Peer-only connections keep their original grants.
pub fn channel_publish_subjects(
    account: &PeerAccount,
    principal: &PeerPrincipal,
) -> Result<Vec<String>, PeerIngressError> {
    let ingress = PeerIngress::new(account.clone());
    TEAM_CHANNEL_AGENT_METHODS
        .into_iter()
        .map(|method| ingress.subject_bound(principal, TEAM_CHANNEL_SERVICE_NAME, method))
        .collect()
}

/// Typed channel requests use the authenticated caller's dedicated reply partition.
#[derive(Clone)]
pub struct ChannelRpcClient {
    requester: PeerRequester,
    encoding: ContentType,
}

impl ChannelRpcClient {
    pub fn new(client: async_nats::Client, config: PeerRequesterConfig) -> Self {
        Self {
            requester: PeerRequester::new(client, config),
            encoding: ContentType::Protobuf,
        }
    }

    pub async fn join_channel(&self, request: &JoinChannelRequest) -> Result<JoinChannelResponse, PeerRpcClientError> {
        self.call("JoinChannel", request).await
    }

    pub async fn leave_channel(
        &self,
        request: &LeaveChannelRequest,
    ) -> Result<LeaveChannelResponse, PeerRpcClientError> {
        self.call("LeaveChannel", request).await
    }

    pub async fn post_to_channel(
        &self,
        request: &PostToChannelRequest,
    ) -> Result<PostToChannelResponse, PeerRpcClientError> {
        self.call("PostToChannel", request).await
    }

    pub async fn advance_reader_cursor(
        &self,
        request: &AdvanceReaderCursorRequest,
    ) -> Result<AdvanceReaderCursorResponse, PeerRpcClientError> {
        self.call("AdvanceReaderCursor", request).await
    }

    pub async fn read_channel(&self, request: &ReadChannelRequest) -> Result<ReadChannelResponse, PeerRpcClientError> {
        self.call("ReadChannel", request).await
    }

    async fn call<Request, Response>(&self, method: &str, request: &Request) -> Result<Response, PeerRpcClientError>
    where
        Request: buffa::Message + serde::Serialize,
        Response: buffa::Message + serde::de::DeserializeOwned,
    {
        let payload = self.encoding.encode(request)?;
        let mut headers = async_nats::HeaderMap::new();
        headers.insert(
            grpc_nats_micro::constants::HEADER_CONTENT_TYPE,
            self.encoding.header_value(),
        );
        let response = self
            .requester
            .request_bound(TEAM_CHANNEL_SERVICE_NAME, method, headers, payload)
            .await?;
        grpc_nats_micro::status_codec::decode_reply(response.headers.as_ref(), &response.payload, self.encoding)
            .map_err(PeerRpcClientError::from)
    }
}
