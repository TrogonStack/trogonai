use grpc_nats_micro::ContentType;
use trogon_peer_nats::{
    PeerAccount, PeerIngress, PeerIngressError, PeerPrincipal, PeerRequester, PeerRequesterConfig, PeerRpcClientError,
};
use trogonai_proto::teams::{
    AdvanceReaderCursorRequest, AdvanceReaderCursorResponse, ClaimPrivateWorkRequest, ClaimPrivateWorkResponse,
    ClaimWorkRequest, ClaimWorkResponse, CompleteWorkRequest, CompleteWorkResponse,
    ConsumeSessionToolPermissionRequest, ConsumeSessionToolPermissionResponse, GetJobRequest, GetJobResponse,
    GetSessionInputRequest, GetSessionInputResponse, GetSessionToolPermissionRequest, GetSessionToolPermissionResponse,
    GetWorkRequest, GetWorkResponse, JoinChannelRequest, JoinChannelResponse, LeaveChannelRequest,
    LeaveChannelResponse, ListChannelsRequest, ListChannelsResponse, ListEligibleWorkRequest, ListEligibleWorkResponse,
    PostToChannelRequest, PostToChannelResponse, ReadChannelRequest, ReadChannelResponse, RenewWorkRequest,
    RenewWorkResponse, RequestSessionInputRequest, RequestSessionInputResponse, RequestSessionToolPermissionRequest,
    RequestSessionToolPermissionResponse, SubmitReviewRequest, SubmitReviewResponse, SubmitStepResultRequest,
    SubmitStepResultResponse, WithdrawSessionToolPermissionRequest, WithdrawSessionToolPermissionResponse,
};

use crate::constants::{
    TEAM_CHANNEL_AGENT_METHODS, TEAM_CHANNEL_SERVICE_NAME, TEAM_INPUT_AGENT_METHODS, TEAM_INPUT_SERVICE_NAME,
    TEAM_JOB_AGENT_METHODS, TEAM_JOB_SERVICE_NAME, TEAM_TOOL_PERMISSION_AGENT_METHODS,
    TEAM_TOOL_PERMISSION_SERVICE_NAME, TEAM_WORK_AGENT_METHODS, TEAM_WORK_SERVICE_NAME,
};

fn publish_subjects(
    account: &PeerAccount,
    principal: &PeerPrincipal,
    service: &str,
    methods: &[&'static str],
) -> Result<Vec<String>, PeerIngressError> {
    let ingress = PeerIngress::new(account.clone());
    methods
        .iter()
        .copied()
        .map(|method| ingress.subject_bound(principal, service, method))
        .collect()
}

/// Additional publish grants for an enrolled Agent. Peer-only connections keep their original grants.
pub fn channel_publish_subjects(
    account: &PeerAccount,
    principal: &PeerPrincipal,
) -> Result<Vec<String>, PeerIngressError> {
    publish_subjects(
        account,
        principal,
        TEAM_CHANNEL_SERVICE_NAME,
        &TEAM_CHANNEL_AGENT_METHODS,
    )
}

/// Opt-in Agent TeamWorkService publish grants. Separate from channel and Peer defaults.
pub fn work_publish_subjects(
    account: &PeerAccount,
    principal: &PeerPrincipal,
) -> Result<Vec<String>, PeerIngressError> {
    publish_subjects(account, principal, TEAM_WORK_SERVICE_NAME, &TEAM_WORK_AGENT_METHODS)
}

/// Minimal Team Work permissions for a dedicated private role worker.
/// A connection with these grants cannot claim arbitrary offers or renew leases.
pub fn private_role_publish_subjects(
    account: &PeerAccount,
    principal: &PeerPrincipal,
) -> Result<Vec<String>, PeerIngressError> {
    publish_subjects(
        account,
        principal,
        TEAM_WORK_SERVICE_NAME,
        &["ListEligibleWork", "GetWork", "ClaimPrivateWork", "CompleteWork"],
    )
}

/// Opt-in Agent TeamJobService publish grants. Separate from channel and Peer defaults.
pub fn job_publish_subjects(account: &PeerAccount, principal: &PeerPrincipal) -> Result<Vec<String>, PeerIngressError> {
    publish_subjects(account, principal, TEAM_JOB_SERVICE_NAME, &TEAM_JOB_AGENT_METHODS)
}

/// Opt-in Agent TeamInputService publish grants. Never includes AnswerSessionInput.
pub fn input_publish_subjects(
    account: &PeerAccount,
    principal: &PeerPrincipal,
) -> Result<Vec<String>, PeerIngressError> {
    publish_subjects(account, principal, TEAM_INPUT_SERVICE_NAME, &TEAM_INPUT_AGENT_METHODS)
}

/// Opt-in Agent TeamToolPermissionService publish grants.
/// Never includes DecideSessionToolPermission.
pub fn tool_permission_publish_subjects(
    account: &PeerAccount,
    principal: &PeerPrincipal,
) -> Result<Vec<String>, PeerIngressError> {
    publish_subjects(
        account,
        principal,
        TEAM_TOOL_PERMISSION_SERVICE_NAME,
        &TEAM_TOOL_PERMISSION_AGENT_METHODS,
    )
}

#[derive(Clone)]
struct BoundRpcClient {
    requester: PeerRequester,
    encoding: ContentType,
    service: &'static str,
}

impl BoundRpcClient {
    fn new(client: async_nats::Client, config: PeerRequesterConfig, service: &'static str) -> Self {
        Self {
            requester: PeerRequester::new(client, config),
            encoding: ContentType::Protobuf,
            service,
        }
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
            .request_bound(self.service, method, headers, payload)
            .await?;
        grpc_nats_micro::status_codec::decode_reply(response.headers.as_ref(), &response.payload, self.encoding)
            .map_err(PeerRpcClientError::from)
    }
}

/// Typed Agent TeamInputService requests over authenticated Peer subjects.
#[derive(Clone)]
pub struct InputRpcClient {
    inner: BoundRpcClient,
}

impl InputRpcClient {
    pub fn new(client: async_nats::Client, config: PeerRequesterConfig) -> Self {
        Self {
            inner: BoundRpcClient::new(client, config, TEAM_INPUT_SERVICE_NAME),
        }
    }

    pub async fn request_session_input(
        &self,
        request: &RequestSessionInputRequest,
    ) -> Result<RequestSessionInputResponse, PeerRpcClientError> {
        self.inner.call("RequestSessionInput", request).await
    }

    pub async fn get_session_input(
        &self,
        request: &GetSessionInputRequest,
    ) -> Result<GetSessionInputResponse, PeerRpcClientError> {
        self.inner.call("GetSessionInput", request).await
    }
}

/// Typed Agent TeamToolPermissionService requests over authenticated Peer subjects.
#[derive(Clone)]
pub struct ToolPermissionRpcClient {
    inner: BoundRpcClient,
}

impl ToolPermissionRpcClient {
    pub fn new(client: async_nats::Client, config: PeerRequesterConfig) -> Self {
        Self {
            inner: BoundRpcClient::new(client, config, TEAM_TOOL_PERMISSION_SERVICE_NAME),
        }
    }

    pub async fn request_session_tool_permission(
        &self,
        request: &RequestSessionToolPermissionRequest,
    ) -> Result<RequestSessionToolPermissionResponse, PeerRpcClientError> {
        self.inner.call("RequestSessionToolPermission", request).await
    }

    pub async fn get_session_tool_permission(
        &self,
        request: &GetSessionToolPermissionRequest,
    ) -> Result<GetSessionToolPermissionResponse, PeerRpcClientError> {
        self.inner.call("GetSessionToolPermission", request).await
    }

    pub async fn consume_session_tool_permission(
        &self,
        request: &ConsumeSessionToolPermissionRequest,
    ) -> Result<ConsumeSessionToolPermissionResponse, PeerRpcClientError> {
        self.inner.call("ConsumeSessionToolPermission", request).await
    }

    pub async fn withdraw_session_tool_permission(
        &self,
        request: &WithdrawSessionToolPermissionRequest,
    ) -> Result<WithdrawSessionToolPermissionResponse, PeerRpcClientError> {
        self.inner.call("WithdrawSessionToolPermission", request).await
    }
}

/// Typed channel requests use the authenticated caller's dedicated reply partition.
#[derive(Clone)]
pub struct ChannelRpcClient {
    inner: BoundRpcClient,
}

impl ChannelRpcClient {
    pub(crate) fn tool_permission_binding(&self) -> (&PeerRequesterConfig, ToolPermissionRpcClient) {
        let tools = ToolPermissionRpcClient {
            inner: BoundRpcClient {
                service: TEAM_TOOL_PERMISSION_SERVICE_NAME,
                ..self.inner.clone()
            },
        };
        (self.inner.requester.config(), tools)
    }

    pub fn new(client: async_nats::Client, config: PeerRequesterConfig) -> Self {
        Self {
            inner: BoundRpcClient::new(client, config, TEAM_CHANNEL_SERVICE_NAME),
        }
    }

    pub async fn list_channels(
        &self,
        request: &ListChannelsRequest,
    ) -> Result<ListChannelsResponse, PeerRpcClientError> {
        self.inner.call("ListChannels", request).await
    }

    pub async fn join_channel(&self, request: &JoinChannelRequest) -> Result<JoinChannelResponse, PeerRpcClientError> {
        self.inner.call("JoinChannel", request).await
    }

    pub async fn leave_channel(
        &self,
        request: &LeaveChannelRequest,
    ) -> Result<LeaveChannelResponse, PeerRpcClientError> {
        self.inner.call("LeaveChannel", request).await
    }

    pub async fn post_to_channel(
        &self,
        request: &PostToChannelRequest,
    ) -> Result<PostToChannelResponse, PeerRpcClientError> {
        self.inner.call("PostToChannel", request).await
    }

    pub async fn advance_reader_cursor(
        &self,
        request: &AdvanceReaderCursorRequest,
    ) -> Result<AdvanceReaderCursorResponse, PeerRpcClientError> {
        self.inner.call("AdvanceReaderCursor", request).await
    }

    pub async fn read_channel(&self, request: &ReadChannelRequest) -> Result<ReadChannelResponse, PeerRpcClientError> {
        self.inner.call("ReadChannel", request).await
    }
}

/// Typed Agent TeamWorkService requests over authenticated Peer subjects.
#[derive(Clone)]
pub struct WorkRpcClient {
    inner: BoundRpcClient,
}

// The broker names a Session caller. Only the Team host can resolve it to
// the Agent that owns the grant. Older hosts cannot confirm this binding.
pub(crate) fn held_by_acting_agent(view: &trogonai_proto::teams::WorkView) -> bool {
    view.acting_agent_id.as_deref().is_some_and(|id| !id.is_empty()) && view.holder_id == view.acting_agent_id
}

impl WorkRpcClient {
    pub fn new(client: async_nats::Client, config: PeerRequesterConfig) -> Self {
        Self {
            inner: BoundRpcClient::new(client, config, TEAM_WORK_SERVICE_NAME),
        }
    }

    pub async fn list_eligible_work(
        &self,
        request: &ListEligibleWorkRequest,
    ) -> Result<ListEligibleWorkResponse, PeerRpcClientError> {
        self.inner.call("ListEligibleWork", request).await
    }

    pub async fn get_work(&self, request: &GetWorkRequest) -> Result<GetWorkResponse, PeerRpcClientError> {
        self.inner.call("GetWork", request).await
    }

    pub async fn claim_work(&self, request: &ClaimWorkRequest) -> Result<ClaimWorkResponse, PeerRpcClientError> {
        self.inner.call("ClaimWork", request).await
    }

    pub async fn claim_private_work(
        &self,
        request: &ClaimPrivateWorkRequest,
    ) -> Result<ClaimPrivateWorkResponse, PeerRpcClientError> {
        self.inner.call("ClaimPrivateWork", request).await
    }

    pub async fn renew_work(&self, request: &RenewWorkRequest) -> Result<RenewWorkResponse, PeerRpcClientError> {
        self.inner.call("RenewWork", request).await
    }

    pub async fn complete_work(
        &self,
        request: &CompleteWorkRequest,
    ) -> Result<CompleteWorkResponse, PeerRpcClientError> {
        self.inner.call("CompleteWork", request).await
    }
}

/// Typed Agent TeamJobService requests over authenticated Peer subjects.
#[derive(Clone)]
pub struct JobRpcClient {
    inner: BoundRpcClient,
}

impl JobRpcClient {
    pub fn new(client: async_nats::Client, config: PeerRequesterConfig) -> Self {
        Self {
            inner: BoundRpcClient::new(client, config, TEAM_JOB_SERVICE_NAME),
        }
    }

    pub async fn get_job(&self, request: &GetJobRequest) -> Result<GetJobResponse, PeerRpcClientError> {
        self.inner.call("GetJob", request).await
    }

    pub async fn submit_review(
        &self,
        request: &SubmitReviewRequest,
    ) -> Result<SubmitReviewResponse, PeerRpcClientError> {
        self.inner.call("SubmitReview", request).await
    }

    pub async fn submit_step_result(
        &self,
        request: &SubmitStepResultRequest,
    ) -> Result<SubmitStepResultResponse, PeerRpcClientError> {
        self.inner.call("SubmitStepResult", request).await
    }
}

#[cfg(test)]
mod tests;
