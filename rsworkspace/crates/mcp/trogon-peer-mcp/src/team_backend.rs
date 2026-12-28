use std::error::Error;
use std::future::Future;

use trogon_peer_nats::PeerRpcClientError;
use trogon_team_rpc::{ChannelRpcClient, WorkRpcClient};
use trogonai_proto::teams::{
    AdvanceReaderCursorRequest, AdvanceReaderCursorResponse, ClaimWorkRequest, ClaimWorkResponse, CompleteWorkRequest,
    CompleteWorkResponse, GetWorkRequest, GetWorkResponse, JoinChannelRequest, JoinChannelResponse,
    LeaveChannelRequest, LeaveChannelResponse, ListChannelsRequest, ListChannelsResponse, ListEligibleWorkRequest,
    ListEligibleWorkResponse, PostToChannelRequest, PostToChannelResponse, ReadChannelRequest, ReadChannelResponse,
    RenewWorkRequest, RenewWorkResponse,
};

/// Agent Team channel RPCs used by opt-in MCP tools.
pub trait TeamChannelBackend: Send + Sync + 'static {
    type Error: Error + Send + Sync + 'static;

    fn list_channels(
        &self,
        request: &ListChannelsRequest,
    ) -> impl Future<Output = Result<ListChannelsResponse, Self::Error>> + Send;

    fn join_channel(
        &self,
        request: &JoinChannelRequest,
    ) -> impl Future<Output = Result<JoinChannelResponse, Self::Error>> + Send;

    fn leave_channel(
        &self,
        request: &LeaveChannelRequest,
    ) -> impl Future<Output = Result<LeaveChannelResponse, Self::Error>> + Send;

    fn post_to_channel(
        &self,
        request: &PostToChannelRequest,
    ) -> impl Future<Output = Result<PostToChannelResponse, Self::Error>> + Send;

    fn advance_reader_cursor(
        &self,
        request: &AdvanceReaderCursorRequest,
    ) -> impl Future<Output = Result<AdvanceReaderCursorResponse, Self::Error>> + Send;

    fn read_channel(
        &self,
        request: &ReadChannelRequest,
    ) -> impl Future<Output = Result<ReadChannelResponse, Self::Error>> + Send;
}

/// Agent Team work RPCs used by opt-in MCP tools.
pub trait TeamWorkBackend: Send + Sync + 'static {
    type Error: Error + Send + Sync + 'static;

    fn list_eligible_work(
        &self,
        request: &ListEligibleWorkRequest,
    ) -> impl Future<Output = Result<ListEligibleWorkResponse, Self::Error>> + Send;

    fn get_work(&self, request: &GetWorkRequest) -> impl Future<Output = Result<GetWorkResponse, Self::Error>> + Send;

    fn claim_work(
        &self,
        request: &ClaimWorkRequest,
    ) -> impl Future<Output = Result<ClaimWorkResponse, Self::Error>> + Send;

    fn renew_work(
        &self,
        request: &RenewWorkRequest,
    ) -> impl Future<Output = Result<RenewWorkResponse, Self::Error>> + Send;

    fn complete_work(
        &self,
        request: &CompleteWorkRequest,
    ) -> impl Future<Output = Result<CompleteWorkResponse, Self::Error>> + Send;
}

impl TeamChannelBackend for ChannelRpcClient {
    type Error = PeerRpcClientError;

    async fn list_channels(&self, request: &ListChannelsRequest) -> Result<ListChannelsResponse, Self::Error> {
        ChannelRpcClient::list_channels(self, request).await
    }

    async fn join_channel(&self, request: &JoinChannelRequest) -> Result<JoinChannelResponse, Self::Error> {
        ChannelRpcClient::join_channel(self, request).await
    }

    async fn leave_channel(&self, request: &LeaveChannelRequest) -> Result<LeaveChannelResponse, Self::Error> {
        ChannelRpcClient::leave_channel(self, request).await
    }

    async fn post_to_channel(&self, request: &PostToChannelRequest) -> Result<PostToChannelResponse, Self::Error> {
        ChannelRpcClient::post_to_channel(self, request).await
    }

    async fn advance_reader_cursor(
        &self,
        request: &AdvanceReaderCursorRequest,
    ) -> Result<AdvanceReaderCursorResponse, Self::Error> {
        ChannelRpcClient::advance_reader_cursor(self, request).await
    }

    async fn read_channel(&self, request: &ReadChannelRequest) -> Result<ReadChannelResponse, Self::Error> {
        ChannelRpcClient::read_channel(self, request).await
    }
}

impl TeamWorkBackend for WorkRpcClient {
    type Error = PeerRpcClientError;

    async fn list_eligible_work(
        &self,
        request: &ListEligibleWorkRequest,
    ) -> Result<ListEligibleWorkResponse, Self::Error> {
        WorkRpcClient::list_eligible_work(self, request).await
    }

    async fn get_work(&self, request: &GetWorkRequest) -> Result<GetWorkResponse, Self::Error> {
        WorkRpcClient::get_work(self, request).await
    }

    async fn claim_work(&self, request: &ClaimWorkRequest) -> Result<ClaimWorkResponse, Self::Error> {
        WorkRpcClient::claim_work(self, request).await
    }

    async fn renew_work(&self, request: &RenewWorkRequest) -> Result<RenewWorkResponse, Self::Error> {
        WorkRpcClient::renew_work(self, request).await
    }

    async fn complete_work(&self, request: &CompleteWorkRequest) -> Result<CompleteWorkResponse, Self::Error> {
        WorkRpcClient::complete_work(self, request).await
    }
}
