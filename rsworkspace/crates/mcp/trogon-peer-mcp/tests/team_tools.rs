#![allow(clippy::expect_used, clippy::panic)]

use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use rmcp::model::CallToolRequestParams;
use rmcp::{ServerHandler, ServiceExt};
use serde_json::{Value, json};
use trogon_peer_mcp::{
    AcknowledgePeerBatch, ConnectorConfigInput, DetachPeer, EnrollPeer, HeartbeatPeer, PeerMcp, PeerMcpError,
    PeerMcpErrorCode, PreparePeerBatch, ReadPeerMessageStatus, ReadPeerRoster, SendPeerMessage, TeamChannelBackend,
    TeamJobBackend, TeamProjectScope, TeamToolHost, TeamTools, TeamWorkBackend,
};
use trogonai_proto::peers::v1alpha1 as v1;
use trogonai_proto::teams::{
    AdvanceReaderCursorRequest, AdvanceReaderCursorResponse, ChannelPost, ChannelPostCapacity, ChannelSummary,
    ClaimWorkRequest, ClaimWorkResponse, CompleteWorkRequest, CompleteWorkResponse, EligibleWork, GetJobRequest,
    GetJobResponse, GetWorkRequest, GetWorkResponse, JobPlan, JobStepView, JobView, JoinChannelRequest,
    JoinChannelResponse, LeaveChannelRequest, LeaveChannelResponse, ListChannelsRequest, ListChannelsResponse,
    ListEligibleWorkRequest, ListEligibleWorkResponse, PostToChannelRequest, PostToChannelResponse, ReadChannelRequest,
    ReadChannelResponse, RenewWorkRequest, RenewWorkResponse, SubmitReviewRequest, SubmitReviewResponse,
    SubmitStepResultRequest, SubmitStepResultResponse, WorkView,
};

#[derive(Clone, Debug, PartialEq)]
enum ChannelCall {
    List(ListChannelsRequest),
    Read(ReadChannelRequest),
    Join(JoinChannelRequest),
    Leave(LeaveChannelRequest),
    MarkRead(AdvanceReaderCursorRequest),
    Post(PostToChannelRequest),
}

#[derive(Clone, Debug, PartialEq)]
enum WorkCall {
    List(ListEligibleWorkRequest),
    Get(GetWorkRequest),
    Claim(ClaimWorkRequest),
    Renew(RenewWorkRequest),
    Complete(CompleteWorkRequest),
}

#[derive(Clone, Debug, PartialEq)]
enum JobCall {
    Get(GetJobRequest),
    SubmitStepResult(SubmitStepResultRequest),
    SubmitReview(SubmitReviewRequest),
}

#[derive(Clone)]
struct ChannelBackend {
    calls: Arc<Mutex<Vec<ChannelCall>>>,
    list_response: Arc<Mutex<ListChannelsResponse>>,
    read_response: Arc<Mutex<ReadChannelResponse>>,
}

#[derive(Clone)]
struct WorkBackend {
    calls: Arc<Mutex<Vec<WorkCall>>>,
    list_response: Arc<Mutex<ListEligibleWorkResponse>>,
}

#[derive(Clone)]
struct JobBackend {
    calls: Arc<Mutex<Vec<JobCall>>>,
}

#[derive(Clone)]
struct PeerBackend;

fn local_peer() -> String {
    "b".repeat(64)
}

fn attachment() -> v1::AttachmentRef {
    v1::AttachmentRef {
        peer_id: Some(local_peer()),
        connector_id: Some("connector_b".into()),
        generation: Some(1),
    }
}

fn config() -> ConnectorConfigInput {
    ConnectorConfigInput {
        installation_id: "installation_b".into(),
        connector_id: "connector_b".into(),
        collaboration_ref: "collaboration_a".into(),
        display_name: "reviewer".into(),
    }
}

fn scope() -> TeamProjectScope {
    TeamProjectScope::new("shop", "checkout").expect("scope")
}

fn request(name: &str, arguments: Value) -> CallToolRequestParams {
    serde_json::from_value(json!({"name": name, "arguments": arguments})).expect("MCP tool request")
}

fn prompt() -> CallToolRequestParams {
    request(
        "peer_prompt_hook",
        json!({"session_id":"native_b","prompt_id":"prompt_1","hook_event_name":"UserPromptSubmit"}),
    )
}

async fn bind<B, Team>(adapter: &PeerMcp<B, Team>)
where
    B: EnrollPeer
        + PreparePeerBatch
        + ReadPeerRoster
        + SendPeerMessage
        + ReadPeerMessageStatus
        + AcknowledgePeerBatch
        + HeartbeatPeer
        + DetachPeer,
    Team: TeamToolHost,
{
    adapter.invoke(prompt()).await.expect("native hook binds connector");
}

fn result_json(result: rmcp::model::CallToolResult) -> Value {
    let value = serde_json::to_value(result).expect("MCP result");
    assert_ne!(value["isError"], true);
    assert_eq!(value["content"].as_array().expect("content").len(), 1);
    serde_json::from_str(value["content"][0]["text"].as_str().expect("text result")).expect("JSON metadata")
}

impl EnrollPeer for PeerBackend {
    type Error = Infallible;

    async fn enroll(&self, _request: v1::EnrollRequest) -> Result<v1::EnrollResponse, Self::Error> {
        Ok(serde_json::from_value(json!({
            "peerId": local_peer(),
            "attachment": {
                "attachmentRef": attachment(),
                "status":"ATTACHMENT_STATUS_ATTACHED",
                "observedAt":"2026-11-02T12:00:00Z",
                "expiresAt":"2026-11-02T12:00:10Z"
            }
        }))
        .expect("enrollment"))
    }
}

impl PreparePeerBatch for PeerBackend {
    type Error = Infallible;

    async fn prepare_batch(&self, _request: v1::PrepareBatchRequest) -> Result<v1::PrepareBatchResponse, Self::Error> {
        Ok(Default::default())
    }
}

impl ReadPeerRoster for PeerBackend {
    type Error = Infallible;

    async fn roster(&self, _request: v1::RosterRequest) -> Result<v1::RosterResponse, Self::Error> {
        Ok(Default::default())
    }
}

impl SendPeerMessage for PeerBackend {
    type Error = Infallible;

    async fn send(&self, _request: v1::SendRequest) -> Result<v1::SendResponse, Self::Error> {
        unreachable!("peer send unused")
    }
}

impl ReadPeerMessageStatus for PeerBackend {
    type Error = Infallible;

    async fn status(&self, _request: v1::StatusRequest) -> Result<v1::StatusResponse, Self::Error> {
        unreachable!("peer status unused")
    }
}

impl AcknowledgePeerBatch for PeerBackend {
    type Error = Infallible;

    async fn acknowledge_batch(
        &self,
        _request: v1::AcknowledgeBatchRequest,
    ) -> Result<v1::AcknowledgeBatchResponse, Self::Error> {
        unreachable!("peer acknowledge unused")
    }
}

impl HeartbeatPeer for PeerBackend {
    type Error = Infallible;

    async fn heartbeat(&self, _request: v1::HeartbeatRequest) -> Result<v1::HeartbeatResponse, Self::Error> {
        Ok(Default::default())
    }
}

impl DetachPeer for PeerBackend {
    type Error = Infallible;

    async fn detach(&self, _request: v1::DetachRequest) -> Result<v1::DetachResponse, Self::Error> {
        Ok(Default::default())
    }
}

impl TeamChannelBackend for ChannelBackend {
    type Error = std::io::Error;

    async fn list_channels(&self, request: &ListChannelsRequest) -> Result<ListChannelsResponse, Self::Error> {
        self.calls
            .lock()
            .expect("calls")
            .push(ChannelCall::List(request.clone()));
        Ok(self.list_response.lock().expect("list").clone())
    }

    async fn join_channel(&self, request: &JoinChannelRequest) -> Result<JoinChannelResponse, Self::Error> {
        self.calls
            .lock()
            .expect("calls")
            .push(ChannelCall::Join(request.clone()));
        Ok(JoinChannelResponse { revision: Some(3) })
    }

    async fn leave_channel(&self, request: &LeaveChannelRequest) -> Result<LeaveChannelResponse, Self::Error> {
        self.calls
            .lock()
            .expect("calls")
            .push(ChannelCall::Leave(request.clone()));
        Ok(LeaveChannelResponse { revision: Some(4) })
    }

    async fn post_to_channel(&self, request: &PostToChannelRequest) -> Result<PostToChannelResponse, Self::Error> {
        self.calls
            .lock()
            .expect("calls")
            .push(ChannelCall::Post(request.clone()));
        Ok(PostToChannelResponse {
            revision: Some(5),
            message_id: Some("msg-2".into()),
        })
    }

    async fn advance_reader_cursor(
        &self,
        request: &AdvanceReaderCursorRequest,
    ) -> Result<AdvanceReaderCursorResponse, Self::Error> {
        self.calls
            .lock()
            .expect("calls")
            .push(ChannelCall::MarkRead(request.clone()));
        Ok(AdvanceReaderCursorResponse { revision: Some(6) })
    }

    async fn read_channel(&self, request: &ReadChannelRequest) -> Result<ReadChannelResponse, Self::Error> {
        self.calls
            .lock()
            .expect("calls")
            .push(ChannelCall::Read(request.clone()));
        if request.channel_id.as_deref() == Some("unavailable") {
            return Err(std::io::Error::other("secret-channel-body"));
        }
        Ok(self.read_response.lock().expect("read").clone())
    }
}

impl TeamWorkBackend for WorkBackend {
    type Error = Infallible;

    async fn list_eligible_work(
        &self,
        request: &ListEligibleWorkRequest,
    ) -> Result<ListEligibleWorkResponse, Self::Error> {
        self.calls.lock().expect("calls").push(WorkCall::List(request.clone()));
        Ok(self.list_response.lock().expect("list").clone())
    }

    async fn get_work(&self, request: &GetWorkRequest) -> Result<GetWorkResponse, Self::Error> {
        self.calls.lock().expect("calls").push(WorkCall::Get(request.clone()));
        Ok(GetWorkResponse {
            work: work_view().into(),
        })
    }

    async fn claim_work(&self, request: &ClaimWorkRequest) -> Result<ClaimWorkResponse, Self::Error> {
        self.calls.lock().expect("calls").push(WorkCall::Claim(request.clone()));
        Ok(ClaimWorkResponse {
            work: work_view().into(),
        })
    }

    async fn renew_work(&self, request: &RenewWorkRequest) -> Result<RenewWorkResponse, Self::Error> {
        self.calls.lock().expect("calls").push(WorkCall::Renew(request.clone()));
        Ok(RenewWorkResponse {
            work: work_view().into(),
        })
    }

    async fn complete_work(&self, request: &CompleteWorkRequest) -> Result<CompleteWorkResponse, Self::Error> {
        self.calls
            .lock()
            .expect("calls")
            .push(WorkCall::Complete(request.clone()));
        Ok(CompleteWorkResponse {
            work: work_view().into(),
        })
    }
}

impl TeamJobBackend for JobBackend {
    type Error = std::io::Error;

    async fn get_job(&self, request: &GetJobRequest) -> Result<GetJobResponse, Self::Error> {
        self.calls.lock().expect("calls").push(JobCall::Get(request.clone()));
        if request.job_id.as_deref() == Some("unavailable") {
            return Err(std::io::Error::other("secret-job-body"));
        }
        Ok(GetJobResponse { job: job_view().into() })
    }

    async fn submit_step_result(
        &self,
        request: &SubmitStepResultRequest,
    ) -> Result<SubmitStepResultResponse, Self::Error> {
        self.calls
            .lock()
            .expect("calls")
            .push(JobCall::SubmitStepResult(request.clone()));
        Ok(SubmitStepResultResponse { job: job_view().into() })
    }

    async fn submit_review(&self, request: &SubmitReviewRequest) -> Result<SubmitReviewResponse, Self::Error> {
        self.calls
            .lock()
            .expect("calls")
            .push(JobCall::SubmitReview(request.clone()));
        Ok(SubmitReviewResponse { job: job_view().into() })
    }
}

fn work_view() -> WorkView {
    WorkView {
        task_id: Some("verify-retry".into()),
        revision: Some(3),
        status: Some("claimed".into()),
        offer_id: Some("offer-1".into()),
        role_id: Some("reviewer".into()),
        correlation_id: Some("checkout-1".into()),
        evidence_ref: Some("input-1".into()),
        required_capabilities: vec!["verify".into()],
        offer_budget: Some(3),
        fencing_token: Some(1),
        holder_id: Some("remy".into()),
        acting_agent_id: Some("remy".into()),
        private_recipient_agent_id: None,
        claim_budget: Some(3),
        claim_expires_at_ms: Some(1_700_000_000_000),
        result_id: None,
        result_correlation_id: None,
        result_evidence_ref: None,
    }
}

fn channel_post(revision: u64, message_id: &str, text: &str) -> ChannelPost {
    ChannelPost {
        revision: Some(revision),
        message_id: Some(message_id.into()),
        sender: Some("agent:quinn".into()),
        text: Some(text.into()),
        reply_to: None,
        mentions: vec!["agent:remy".into()],
    }
}

fn default_channel_read() -> ReadChannelResponse {
    // Joined first page: durable cursor behind one unread post at the tip.
    ReadChannelResponse {
        revision: Some(2),
        joined: Some(true),
        archived: Some(false),
        cursor: Some(1),
        posts: vec![channel_post(2, "msg-1", "secret-channel-body")],
        post_capacity: None,
        successor_channel_id: None,
        recovery_available: None,
    }
}

fn continuation_channel_read() -> ReadChannelResponse {
    // After catching up past revision 2, the tip advanced and the durable cursor may move.
    ReadChannelResponse {
        revision: Some(4),
        joined: Some(true),
        archived: Some(false),
        cursor: Some(3),
        posts: vec![channel_post(4, "msg-2", "continuation-body")],
        post_capacity: None,
        successor_channel_id: None,
        recovery_available: None,
    }
}

fn empty_nonmember_channel_read() -> ReadChannelResponse {
    ReadChannelResponse {
        revision: Some(2),
        joined: Some(false),
        archived: Some(false),
        cursor: None,
        posts: vec![],
        post_capacity: None,
        successor_channel_id: None,
        recovery_available: None,
    }
}

fn channel_backend(list: ListChannelsResponse) -> ChannelBackend {
    ChannelBackend {
        calls: Arc::new(Mutex::new(Vec::new())),
        list_response: Arc::new(Mutex::new(list)),
        read_response: Arc::new(Mutex::new(default_channel_read())),
    }
}

fn work_backend(list: ListEligibleWorkResponse) -> WorkBackend {
    WorkBackend {
        calls: Arc::new(Mutex::new(Vec::new())),
        list_response: Arc::new(Mutex::new(list)),
    }
}

fn default_channel_list() -> ListChannelsResponse {
    ListChannelsResponse {
        channels: vec![ChannelSummary {
            channel_id: Some("reviews".into()),
            revision: Some(2),
            joined: Some(true),
            archived: Some(false),
            unread_posts: None,
        }],
        next_after_channel_id: None,
    }
}

fn channel_summary(channel_id: &str, revision: u64) -> ChannelSummary {
    ChannelSummary {
        channel_id: Some(channel_id.into()),
        revision: Some(revision),
        joined: Some(true),
        archived: Some(false),
        unread_posts: None,
    }
}

fn default_work_list() -> ListEligibleWorkResponse {
    ListEligibleWorkResponse {
        offers: vec![EligibleWork {
            private_only: None,
            private_request_ready: None,
            task_id: Some("verify-retry".into()),
            revision: Some(2),
            role_id: Some("reviewer".into()),
            offer_budget: Some(3),
        }],
        next_after_task_id: None,
    }
}

fn offer(task_id: &str, revision: u64) -> EligibleWork {
    EligibleWork {
        private_only: None,
        private_request_ready: None,
        task_id: Some(task_id.into()),
        revision: Some(revision),
        role_id: Some("reviewer".into()),
        offer_budget: Some(3),
    }
}

fn private_offer(task_id: &str, revision: u64) -> EligibleWork {
    EligibleWork {
        private_only: Some(true),
        // Readiness stays host-local; MCP must never surface it.
        private_request_ready: Some(true),
        task_id: Some(task_id.into()),
        revision: Some(revision),
        role_id: Some("reviewer".into()),
        offer_budget: Some(3),
    }
}

fn job_view() -> JobView {
    JobView {
        job_id: Some("checkout-verify".into()),
        revision: Some(2),
        status: Some("open".into()),
        plan: JobPlan {
            request_id: Some("plan-1".into()),
            steps: vec![],
            panels: vec![],
        }
        .into(),
        steps: vec![JobStepView {
            step_id: Some("implement".into()),
            assignee_agent_id: Some("remy".into()),
            status: Some("ready".into()),
            result_id: None,
            evidence_ref: None,
        }],
        panels: vec![],
    }
}

fn team_adapter(
    channel: Option<ChannelBackend>,
    work: Option<WorkBackend>,
    job: Option<JobBackend>,
) -> PeerMcp<PeerBackend, TeamTools<ChannelBackend, WorkBackend, JobBackend>> {
    PeerMcp::with_team(PeerBackend, config(), TeamTools::new(scope(), channel, work, job)).expect("config")
}

#[tokio::test]
async fn peer_defaults_omit_team_tools_until_opted_in() {
    let adapter = PeerMcp::new(PeerBackend, config()).expect("config");
    for name in [
        "team_channel_list",
        "team_channel_read",
        "team_channel_post",
        "team_work_list",
        "team_work_get",
        "team_work_complete",
        "team_job_get",
        "team_job_submit_step_result",
        "team_job_submit_review",
    ] {
        assert!(ServerHandler::get_tool(&adapter, name).is_none());
    }
    assert!(ServerHandler::get_tool(&adapter, "peer_send").is_some());
    let error = adapter
        .invoke(request("team_channel_read", json!({"channel":"reviews"})))
        .await
        .expect_err("disabled");
    assert_eq!(error.code(), PeerMcpErrorCode::UnsupportedTool);
}

#[tokio::test]
async fn channel_tools_use_trusted_scope_and_requester_identity_only() {
    let channel = channel_backend(default_channel_list());
    let calls = channel.calls.clone();
    let adapter = team_adapter(Some(channel), None, None);
    bind(&adapter).await;
    for name in [
        "team_channel_list",
        "team_channel_read",
        "team_channel_join",
        "team_channel_leave",
        "team_channel_mark_read",
        "team_channel_post",
    ] {
        let tool = ServerHandler::get_tool(&adapter, name).expect(name);
        assert_eq!(tool.input_schema.get("additionalProperties"), Some(&json!(false)));
        let properties = tool.input_schema.get("properties").and_then(Value::as_object);
        for field in ["caller", "actor", "sender", "project", "team", "tenant", "connection"] {
            assert!(
                properties.is_none_or(|properties| properties.get(field).is_none()),
                "{name} exposes {field}"
            );
        }
    }
    assert!(ServerHandler::get_tool(&adapter, "team_work_get").is_none());
    assert!(ServerHandler::get_tool(&adapter, "team_work_list").is_none());

    let listed = result_json(
        adapter
            .invoke(request("team_channel_list", json!({})))
            .await
            .expect("list"),
    );
    assert_eq!(listed["channels"].as_array().expect("channels").len(), 1);
    assert_eq!(listed["channels"][0]["channel_id"], "reviews");
    assert!(listed.get("next_after_channel_id").is_none());
    assert!(listed["channels"][0].get("unread_posts").is_none());
    assert!(listed["channels"][0].get("text").is_none());
    assert!(listed["channels"][0].get("posts").is_none());
    assert!(listed["channels"][0].get("message_id").is_none());
    let list_tool = ServerHandler::get_tool(&adapter, "team_channel_list").expect("list tool");
    let list_description = list_tool.description.as_deref().expect("list description");
    assert!(list_description.contains("unread_posts"));
    assert!(list_description.contains("omitted count is unknown"));
    assert!(ServerHandler::get_tool(&adapter, "team_job_get").is_none());

    let page = result_json(
        adapter
            .invoke(request("team_channel_read", json!({"channel":"reviews","limit":16})))
            .await
            .expect("read"),
    );
    assert_eq!(page["revision"], 2);
    assert_eq!(page["posts"][0]["text"], "secret-channel-body");
    assert_eq!(
        result_json(
            adapter
                .invoke(request("team_channel_join", json!({"channel":"reviews","revision":2})))
                .await
                .expect("join")
        )["revision"],
        3
    );
    assert_eq!(
        result_json(
            adapter
                .invoke(request(
                    "team_channel_post",
                    json!({
                        "channel":"reviews",
                        "revision":3,
                        "request_id":"review-1",
                        "text":"Retry released",
                        "mentions":["agent:quinn"]
                    }),
                ))
                .await
                .expect("post")
        )["message_id"],
        "msg-2"
    );
    assert_eq!(
        result_json(
            adapter
                .invoke(request(
                    "team_channel_mark_read",
                    json!({"channel":"reviews","revision":5,"cursor":5}),
                ))
                .await
                .expect("mark")
        )["revision"],
        6
    );

    {
        let recorded = calls.lock().expect("calls");
        assert_eq!(recorded.len(), 5);
        let ChannelCall::List(list) = &recorded[0] else {
            panic!("expected list");
        };
        assert_eq!(list.project_id.as_option().map(|id| id.value.as_str()), Some("shop"));
        assert_eq!(
            list.team_id.as_option().and_then(|id| id.value.as_deref()),
            Some("checkout")
        );
        assert_eq!(list.page_size, None);
        assert_eq!(list.after_channel_id, None);
        let ChannelCall::Read(read) = &recorded[1] else {
            panic!("expected read");
        };
        assert_eq!(read.project_id.as_option().map(|id| id.value.as_str()), Some("shop"));
        assert_eq!(
            read.team_id.as_option().and_then(|id| id.value.as_deref()),
            Some("checkout")
        );
        assert_eq!(read.channel_id.as_deref(), Some("reviews"));
        assert_eq!(read.limit, Some(16));
        let ChannelCall::Post(post) = &recorded[3] else {
            panic!("expected post");
        };
        assert_eq!(post.text.as_deref(), Some("Retry released"));
    }
    let duplicate = adapter
        .invoke(request(
            "team_channel_post",
            json!({
                "channel":"reviews","revision":6,"request_id":"review-2","text":"duplicate",
                "mentions":["agent:quinn","agent:quinn"]
            }),
        ))
        .await
        .expect_err("duplicate mention");
    assert_eq!(duplicate.code(), PeerMcpErrorCode::InvalidArguments);
    assert_eq!(calls.lock().expect("calls").len(), 5);
    let rejected = adapter
        .invoke(request(
            "team_channel_post",
            json!({
                "channel":"reviews",
                "revision":0,
                "request_id":"review-2",
                "text":"must-not-leak"
            }),
        ))
        .await
        .expect_err("revision");
    assert_eq!(rejected.code(), PeerMcpErrorCode::InvalidArguments);
}

#[tokio::test]
async fn work_tools_reject_caller_overrides_and_preserve_safe_pages() {
    let work = work_backend(default_work_list());
    let calls = work.calls.clone();
    let adapter = team_adapter(None, Some(work), None);
    bind(&adapter).await;
    for name in [
        "team_work_list",
        "team_work_get",
        "team_work_claim",
        "team_work_renew",
        "team_work_complete",
    ] {
        let tool = ServerHandler::get_tool(&adapter, name).expect(name);
        let properties = tool.input_schema.get("properties").and_then(Value::as_object);
        for field in ["caller", "actor", "sender", "project", "team", "tenant", "connection"] {
            assert!(
                properties.is_none_or(|properties| properties.get(field).is_none()),
                "{name} exposes {field}"
            );
        }
    }
    assert!(ServerHandler::get_tool(&adapter, "team_channel_read").is_none());
    assert!(ServerHandler::get_tool(&adapter, "team_channel_list").is_none());

    let listed = result_json(
        adapter
            .invoke(request("team_work_list", json!({})))
            .await
            .expect("list"),
    );
    assert_eq!(listed["offers"].as_array().expect("offers").len(), 1);
    assert_eq!(listed["offers"][0]["task_id"], "verify-retry");
    assert_eq!(listed["offers"][0]["role_id"], "reviewer");
    assert_eq!(listed["offers"][0]["offer_budget"], 3);
    assert!(listed.get("next_after_task_id").is_none());
    assert!(listed["offers"][0].get("private_only").is_none());
    assert!(listed["offers"][0].get("private_request_ready").is_none());
    assert!(listed["offers"][0].get("correlation_id").is_none());
    assert!(listed["offers"][0].get("evidence_ref").is_none());
    assert!(listed["offers"][0].get("text").is_none());
    assert!(ServerHandler::get_tool(&adapter, "team_job_get").is_none());
    let list_tool = ServerHandler::get_tool(&adapter, "team_work_list").expect("list tool");
    let list_description = list_tool.description.as_deref().expect("list description");
    assert!(list_description.contains("private_only"));
    assert!(list_description.contains("team-peer run-role"));
    assert!(list_description.contains("team_work_claim cannot claim"));
    let claim_tool = ServerHandler::get_tool(&adapter, "team_work_claim").expect("claim tool");
    let claim_description = claim_tool.description.as_deref().expect("claim description");
    assert!(claim_description.contains("private_only"));
    assert!(claim_description.contains("team-peer run-role"));

    let page = result_json(
        adapter
            .invoke(request("team_work_get", json!({"task":"verify-retry"})))
            .await
            .expect("get"),
    );
    assert_eq!(page["task_id"], "verify-retry");
    assert_eq!(page["fencing_token"], 1);
    assert_eq!(page["claim_expires_at_ms"], 1_700_000_000_000u64);

    assert!(
        adapter
            .invoke(request(
                "team_work_claim",
                json!({
                    "task":"verify-retry",
                    "revision":2,
                    "role":"reviewer",
                    "budget":3,
                    "caller":"intruder"
                }),
            ))
            .await
            .is_err()
    );
    assert!(
        adapter
            .invoke(request(
                "team_work_claim",
                json!({
                    "task":"verify-retry",
                    "revision":2,
                    "role":"reviewer",
                    "project":"other"
                }),
            ))
            .await
            .is_err()
    );

    result_json(
        adapter
            .invoke(request(
                "team_work_claim",
                json!({"task":"verify-retry","revision":2,"role":"reviewer","budget":3}),
            ))
            .await
            .expect("claim"),
    );
    result_json(
        adapter
            .invoke(request(
                "team_work_renew",
                json!({"task":"verify-retry","revision":3,"fencing_token":1}),
            ))
            .await
            .expect("renew"),
    );
    result_json(
        adapter
            .invoke(request(
                "team_work_complete",
                json!({
                    "task":"verify-retry",
                    "revision":4,
                    "fencing_token":1,
                    "result_id":"result-1",
                    "correlation_id":"checkout-1",
                    "evidence_ref":"report-1"
                }),
            ))
            .await
            .expect("complete"),
    );

    let recorded = calls.lock().expect("calls");
    assert_eq!(recorded.len(), 5);
    let WorkCall::List(list) = &recorded[0] else {
        panic!("expected list");
    };
    assert_eq!(list.project_id.as_option().map(|id| id.value.as_str()), Some("shop"));
    assert_eq!(
        list.team_id.as_option().and_then(|id| id.value.as_deref()),
        Some("checkout")
    );
    assert_eq!(list.page_size, None);
    assert_eq!(list.after_task_id, None);
    let WorkCall::Claim(claim) = &recorded[2] else {
        panic!("expected claim");
    };
    assert_eq!(claim.project_id.as_option().map(|id| id.value.as_str()), Some("shop"));
    assert_eq!(
        claim.team_id.as_option().and_then(|id| id.value.as_deref()),
        Some("checkout")
    );
    assert_eq!(claim.task_id.as_deref(), Some("verify-retry"));
    assert_eq!(claim.role_id.as_deref(), Some("reviewer"));
    assert_eq!(claim.budget, Some(3));
}

#[tokio::test]
async fn channel_list_pages_opt_in_and_rejects_cursor_without_size() {
    let channel = channel_backend(ListChannelsResponse {
        channels: vec![channel_summary("channel-a", 1), channel_summary("channel-b", 2)],
        next_after_channel_id: Some("channel-b".into()),
    });
    let calls = channel.calls.clone();
    let list_response = channel.list_response.clone();
    let adapter = team_adapter(Some(channel), None, None);
    bind(&adapter).await;

    let first = result_json(
        adapter
            .invoke(request("team_channel_list", json!({"page_size":2})))
            .await
            .expect("first page"),
    );
    assert_eq!(first["channels"].as_array().expect("channels").len(), 2);
    assert_eq!(first["next_after_channel_id"], "channel-b");

    *list_response.lock().expect("list") = ListChannelsResponse {
        channels: vec![channel_summary("channel-c", 3)],
        next_after_channel_id: None,
    };
    let second = result_json(
        adapter
            .invoke(request(
                "team_channel_list",
                json!({"page_size":2,"after_channel_id":"channel-b"}),
            ))
            .await
            .expect("second page"),
    );
    assert_eq!(second["channels"].as_array().expect("channels").len(), 1);
    assert_eq!(second["channels"][0]["channel_id"], "channel-c");
    assert!(second.get("next_after_channel_id").is_none());

    {
        let recorded = calls.lock().expect("calls");
        assert_eq!(recorded.len(), 2);
        let ChannelCall::List(first_req) = &recorded[0] else {
            panic!("expected list");
        };
        assert_eq!(first_req.page_size, Some(2));
        assert_eq!(first_req.after_channel_id, None);
        let ChannelCall::List(second_req) = &recorded[1] else {
            panic!("expected list");
        };
        assert_eq!(second_req.page_size, Some(2));
        assert_eq!(second_req.after_channel_id.as_deref(), Some("channel-b"));
    }

    for (args, label) in [
        (json!({"after_channel_id":"channel-b"}), "cursor without size"),
        (json!({"page_size":0}), "zero page"),
        (json!({"page_size":129}), "oversized page"),
        (json!({"page_size":2,"after_channel_id":"bad\nid"}), "opaque cursor"),
    ] {
        let error = adapter
            .invoke(request("team_channel_list", args))
            .await
            .expect_err(label);
        assert_eq!(error.code(), PeerMcpErrorCode::InvalidArguments, "{label}");
    }
    assert_eq!(calls.lock().expect("calls").len(), 2);

    *list_response.lock().expect("list") = ListChannelsResponse {
        channels: vec![channel_summary("channel-a", 1)],
        next_after_channel_id: Some("channel-z".into()),
    };
    let mismatched = adapter
        .invoke(request("team_channel_list", json!({"page_size":1})))
        .await
        .expect_err("mismatched cursor");
    assert_eq!(mismatched.code(), PeerMcpErrorCode::InvalidMetadata);

    *list_response.lock().expect("list") = ListChannelsResponse {
        channels: vec![],
        next_after_channel_id: Some("channel-a".into()),
    };
    let empty_with_next = adapter
        .invoke(request("team_channel_list", json!({"page_size":1})))
        .await
        .expect_err("empty with next");
    assert_eq!(empty_with_next.code(), PeerMcpErrorCode::InvalidMetadata);
    *list_response.lock().expect("list") = ListChannelsResponse {
        channels: vec![channel_summary("channel-a", 1), channel_summary("channel-b", 2)],
        next_after_channel_id: Some("channel-b".into()),
    };
    for args in [
        json!({"page_size":1}),
        json!({"page_size":2,"after_channel_id":"channel-b"}),
    ] {
        let error = adapter
            .invoke(request("team_channel_list", args))
            .await
            .expect_err("page bounds ignored");
        assert_eq!(error.code(), PeerMcpErrorCode::InvalidMetadata);
    }
    for second in ["channel-a", "channel-b"] {
        *list_response.lock().expect("list") = ListChannelsResponse {
            channels: vec![channel_summary("channel-b", 1), channel_summary(second, 2)],
            next_after_channel_id: None,
        };
        let invalid = adapter
            .invoke(request("team_channel_list", json!({"page_size":2})))
            .await
            .expect_err("unordered channel IDs");
        assert_eq!(invalid.code(), PeerMcpErrorCode::InvalidMetadata);
    }
    assert_eq!(calls.lock().expect("calls").len(), 8);
}

#[tokio::test]
async fn channel_list_projects_member_unread_posts_without_extra_reads() {
    let channel = channel_backend(ListChannelsResponse {
        channels: vec![
            ChannelSummary {
                channel_id: Some("alpha".into()),
                revision: Some(5),
                joined: Some(true),
                archived: Some(false),
                unread_posts: Some(2),
            },
            ChannelSummary {
                channel_id: Some("beta".into()),
                revision: Some(3),
                joined: Some(true),
                archived: Some(true),
                unread_posts: Some(0),
            },
        ],
        next_after_channel_id: None,
    });
    let calls = channel.calls.clone();
    let list_response = channel.list_response.clone();
    let adapter = team_adapter(Some(channel), None, None);
    bind(&adapter).await;

    let listed = result_json(
        adapter
            .invoke(request("team_channel_list", json!({})))
            .await
            .expect("list"),
    );
    assert_eq!(listed["channels"][0]["unread_posts"], 2);
    assert_eq!(listed["channels"][1]["unread_posts"], 0);
    assert_eq!(calls.lock().expect("calls").len(), 1);

    for invalid in [
        ChannelSummary {
            channel_id: Some("outsider".into()),
            revision: Some(5),
            joined: Some(false),
            archived: Some(false),
            unread_posts: Some(0),
        },
        ChannelSummary {
            channel_id: Some("full".into()),
            revision: Some(5),
            joined: Some(true),
            archived: Some(false),
            unread_posts: Some(4),
        },
    ] {
        *list_response.lock().expect("list") = ListChannelsResponse {
            channels: vec![invalid],
            next_after_channel_id: None,
        };
        let error = adapter
            .invoke(request("team_channel_list", json!({})))
            .await
            .expect_err("invalid unread metadata");
        assert_eq!(error.code(), PeerMcpErrorCode::InvalidMetadata);
    }
    assert_eq!(calls.lock().expect("calls").len(), 3);
}

#[tokio::test]
async fn work_list_maps_private_only_on_mixed_pages_without_leaking_binding() {
    let mut unbound = offer("task-c", 3);
    unbound.private_only = Some(false);
    unbound.private_request_ready = Some(true);
    let work = work_backend(ListEligibleWorkResponse {
        offers: vec![offer("task-a", 1), private_offer("task-b", 2), unbound],
        next_after_task_id: Some("task-c".into()),
    });
    let list_response = work.list_response.clone();
    let adapter = team_adapter(None, Some(work), None);
    bind(&adapter).await;

    let first = result_json(
        adapter
            .invoke(request("team_work_list", json!({"page_size":3})))
            .await
            .expect("mixed page"),
    );
    let offers = first["offers"].as_array().expect("offers");
    assert_eq!(offers.len(), 3);
    assert_eq!(offers[0]["task_id"], "task-a");
    assert!(offers[0].get("private_only").is_none());
    assert!(offers[0].get("private_request_ready").is_none());
    assert_eq!(offers[1]["task_id"], "task-b");
    assert_eq!(offers[1]["private_only"], true);
    let mut private_keys = offers[1]
        .as_object()
        .expect("private row")
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    private_keys.sort_unstable();
    assert_eq!(
        private_keys,
        ["offer_budget", "private_only", "revision", "role_id", "task_id"]
    );
    assert_eq!(offers[2]["task_id"], "task-c");
    assert!(offers[2].get("private_only").is_none());
    assert!(offers[2].get("private_request_ready").is_none());
    assert_eq!(first["next_after_task_id"], "task-c");

    *list_response.lock().expect("list") = ListEligibleWorkResponse {
        offers: vec![offer("task-d", 4)],
        next_after_task_id: None,
    };
    let second = result_json(
        adapter
            .invoke(request(
                "team_work_list",
                json!({"page_size":3,"after_task_id":"task-c"}),
            ))
            .await
            .expect("next page"),
    );
    assert_eq!(second["offers"].as_array().expect("offers").len(), 1);
    assert_eq!(second["offers"][0]["task_id"], "task-d");
    assert!(second["offers"][0].get("private_only").is_none());
    assert!(second.get("next_after_task_id").is_none());
}

#[tokio::test]
async fn work_list_pages_opt_in_and_rejects_cursor_without_size() {
    let work = work_backend(ListEligibleWorkResponse {
        offers: vec![offer("task-a", 1), offer("task-b", 2)],
        next_after_task_id: Some("task-b".into()),
    });
    let calls = work.calls.clone();
    let list_response = work.list_response.clone();
    let adapter = team_adapter(None, Some(work), None);
    bind(&adapter).await;

    let first = result_json(
        adapter
            .invoke(request("team_work_list", json!({"page_size":2})))
            .await
            .expect("first page"),
    );
    assert_eq!(first["offers"].as_array().expect("offers").len(), 2);
    assert_eq!(first["next_after_task_id"], "task-b");

    *list_response.lock().expect("list") = ListEligibleWorkResponse {
        offers: vec![offer("task-c", 3)],
        next_after_task_id: None,
    };
    let second = result_json(
        adapter
            .invoke(request(
                "team_work_list",
                json!({"page_size":2,"after_task_id":"task-b"}),
            ))
            .await
            .expect("second page"),
    );
    assert_eq!(second["offers"].as_array().expect("offers").len(), 1);
    assert_eq!(second["offers"][0]["task_id"], "task-c");
    assert!(second.get("next_after_task_id").is_none());

    {
        let recorded = calls.lock().expect("calls");
        assert_eq!(recorded.len(), 2);
        let WorkCall::List(first_req) = &recorded[0] else {
            panic!("expected list");
        };
        assert_eq!(first_req.page_size, Some(2));
        assert_eq!(first_req.after_task_id, None);
        let WorkCall::List(second_req) = &recorded[1] else {
            panic!("expected list");
        };
        assert_eq!(second_req.page_size, Some(2));
        assert_eq!(second_req.after_task_id.as_deref(), Some("task-b"));
    }

    for (args, label) in [
        (json!({"after_task_id":"task-b"}), "cursor without size"),
        (json!({"page_size":0}), "zero page"),
        (json!({"page_size":129}), "oversized page"),
        (json!({"page_size":2,"after_task_id":"bad\nid"}), "opaque cursor"),
    ] {
        let error = adapter.invoke(request("team_work_list", args)).await.expect_err(label);
        assert_eq!(error.code(), PeerMcpErrorCode::InvalidArguments, "{label}");
    }
    assert_eq!(calls.lock().expect("calls").len(), 2);

    *list_response.lock().expect("list") = ListEligibleWorkResponse {
        offers: vec![offer("task-a", 1)],
        next_after_task_id: Some("task-z".into()),
    };
    let mismatched = adapter
        .invoke(request("team_work_list", json!({"page_size":1})))
        .await
        .expect_err("mismatched cursor");
    assert_eq!(mismatched.code(), PeerMcpErrorCode::InvalidMetadata);

    *list_response.lock().expect("list") = ListEligibleWorkResponse {
        offers: vec![],
        next_after_task_id: Some("task-a".into()),
    };
    let empty_with_next = adapter
        .invoke(request("team_work_list", json!({"page_size":1})))
        .await
        .expect_err("empty with next");
    assert_eq!(empty_with_next.code(), PeerMcpErrorCode::InvalidMetadata);
    *list_response.lock().expect("list") = ListEligibleWorkResponse {
        offers: vec![offer("task-a", 1), offer("task-b", 2)],
        next_after_task_id: Some("task-b".into()),
    };
    for args in [json!({"page_size":1}), json!({"page_size":2,"after_task_id":"task-b"})] {
        let error = adapter
            .invoke(request("team_work_list", args))
            .await
            .expect_err("page bounds ignored");
        assert_eq!(error.code(), PeerMcpErrorCode::InvalidMetadata);
    }
    assert_eq!(calls.lock().expect("calls").len(), 6);
}

#[tokio::test]
async fn list_tools_reject_injected_args_and_validate_bounded_pages() {
    let channel = channel_backend(default_channel_list());
    let channel_calls = channel.calls.clone();
    let channel_list = channel.list_response.clone();
    let work = work_backend(default_work_list());
    let work_calls = work.calls.clone();
    let work_list = work.list_response.clone();
    let adapter = team_adapter(Some(channel), Some(work), None);
    bind(&adapter).await;

    for (name, args) in [
        ("team_channel_list", json!({"project":"other"})),
        ("team_channel_list", json!({"team":"ops"})),
        ("team_channel_list", json!({"caller":"intruder"})),
        ("team_channel_list", json!({"channel":"reviews"})),
        ("team_work_list", json!({"project":"other"})),
        ("team_work_list", json!({"actor":"intruder"})),
        ("team_work_list", json!({"task":"verify-retry"})),
        ("team_work_list", json!({"connection":"foreign"})),
    ] {
        let error = adapter.invoke(request(name, args)).await.expect_err(name);
        assert_eq!(error.code(), PeerMcpErrorCode::InvalidArguments, "{name}");
    }
    assert!(channel_calls.lock().expect("calls").is_empty());
    assert!(work_calls.lock().expect("calls").is_empty());

    *channel_list.lock().expect("list") = ListChannelsResponse {
        channels: (0..129)
            .map(|index| ChannelSummary {
                channel_id: Some(format!("channel-{index}")),
                revision: Some(1),
                joined: Some(false),
                archived: Some(false),
                unread_posts: None,
            })
            .collect(),
        next_after_channel_id: None,
    };
    let overflow = adapter
        .invoke(request("team_channel_list", json!({})))
        .await
        .expect_err("overflow");
    assert_eq!(overflow.code(), PeerMcpErrorCode::InvalidMetadata);

    *work_list.lock().expect("list") = ListEligibleWorkResponse {
        offers: vec![EligibleWork {
            private_only: None,
            private_request_ready: None,
            task_id: Some("bad\nid".into()),
            revision: Some(1),
            role_id: Some("reviewer".into()),
            offer_budget: Some(1),
        }],
        next_after_task_id: None,
    };
    let invalid = adapter
        .invoke(request("team_work_list", json!({})))
        .await
        .expect_err("opaque");
    assert_eq!(invalid.code(), PeerMcpErrorCode::InvalidMetadata);

    for value in [None, Some(0)] {
        let mut incomplete = default_work_list();
        incomplete.offers[0].offer_budget = value;
        *work_list.lock().expect("list") = incomplete;
        let error = adapter
            .invoke(request("team_work_list", json!({})))
            .await
            .expect_err("missing budget");
        assert_eq!(error.code(), PeerMcpErrorCode::InvalidMetadata);
        let mut incomplete = default_channel_list();
        incomplete.channels[0].revision = value;
        *channel_list.lock().expect("list") = incomplete;
        let error = adapter
            .invoke(request("team_channel_list", json!({})))
            .await
            .expect_err("missing revision");
        assert_eq!(error.code(), PeerMcpErrorCode::InvalidMetadata);
    }
}

#[tokio::test]
async fn channel_read_does_not_advance_cursor() {
    let channel = channel_backend(default_channel_list());
    let calls = channel.calls.clone();
    let read = channel.read_response.clone();
    let adapter = team_adapter(Some(channel), None, None);
    bind(&adapter).await;
    let first_page = result_json(
        adapter
            .invoke(request("team_channel_read", json!({"channel":"reviews"})))
            .await
            .expect("read"),
    );
    assert_eq!(first_page["revision"], 2);
    assert_eq!(first_page["posts"].as_array().expect("posts").len(), 1);
    assert_eq!(first_page["posts"][0]["revision"], 2);

    *read.lock().expect("read") = continuation_channel_read();
    let continued = result_json(
        adapter
            .invoke(request(
                "team_channel_read",
                json!({"channel":"reviews","after_revision":2,"limit":1}),
            ))
            .await
            .expect("continue"),
    );
    assert_eq!(continued["revision"], 4);
    assert_eq!(continued["cursor"], 3);
    assert_eq!(continued["posts"].as_array().expect("posts").len(), 1);
    assert_eq!(continued["posts"][0]["revision"], 4);
    assert_eq!(continued["posts"][0]["text"], "continuation-body");

    let invalid = adapter
        .invoke(request(
            "team_channel_read",
            json!({"channel":"reviews","after_revision":0}),
        ))
        .await
        .expect_err("invalid position");
    assert_eq!(invalid.code(), PeerMcpErrorCode::InvalidArguments);
    let recorded = calls.lock().expect("calls");
    let [ChannelCall::Read(first), ChannelCall::Read(next)] = recorded.as_slice() else {
        panic!("expected only two reads");
    };
    assert_eq!(first.after_revision, None);
    assert_eq!(next.after_revision, Some(2));
    assert_eq!(next.limit, Some(1));
    assert_eq!(next.channel_id, first.channel_id);
}

#[tokio::test]
async fn channel_read_rejects_pages_outside_requested_bounds() {
    let channel = channel_backend(default_channel_list());
    let read = channel.read_response.clone();
    let adapter = team_adapter(Some(channel), None, None);
    bind(&adapter).await;

    *read.lock().expect("read") = empty_nonmember_channel_read();
    let empty = result_json(
        adapter
            .invoke(request("team_channel_read", json!({"channel":"reviews"})))
            .await
            .expect("empty nonmember"),
    );
    assert_eq!(empty["joined"], false);
    assert!(empty["posts"].as_array().expect("posts").is_empty());
    assert!(empty.get("cursor").is_none() || empty["cursor"].is_null());

    let mut oversized = default_channel_read();
    oversized.revision = Some(3);
    oversized.posts.push(channel_post(3, "msg-2", "second"));
    let mut duplicate = oversized.clone();
    duplicate.posts[1].message_id = duplicate.posts[0].message_id.clone();
    let mut repeated_position = oversized.clone();
    repeated_position.posts[1].revision = Some(2);
    let mut descending = oversized.clone();
    descending.posts.reverse();
    let mut outsider = empty_nonmember_channel_read();
    outsider.posts = default_channel_read().posts;
    let mut beyond_tip = default_channel_read();
    beyond_tip.posts[0].revision = Some(3);
    let mut behind_cursor = default_channel_read();
    behind_cursor.cursor = Some(2);
    for (reply, limit, after) in [
        (oversized, 1, None),
        (duplicate, 2, None),
        (repeated_position, 2, None),
        (descending, 2, None),
        (outsider, 2, None),
        (beyond_tip, 2, None),
        (behind_cursor, 2, None),
        (default_channel_read(), 2, Some(2)),
        (default_channel_read(), 2, Some(3)),
    ] {
        *read.lock().expect("read") = reply;
        let mut input = json!({"channel":"reviews","limit":limit});
        if let Some(after) = after {
            input["after_revision"] = json!(after);
        }
        let error = adapter
            .invoke(request("team_channel_read", input))
            .await
            .expect_err("invalid page");
        assert_eq!(error.code(), PeerMcpErrorCode::InvalidMetadata);
    }
}

#[tokio::test]
async fn channel_read_projects_post_capacity_and_rejects_contradiction() {
    let channel = channel_backend(default_channel_list());
    let read = channel.read_response.clone();
    let adapter = team_adapter(Some(channel), None, None);
    bind(&adapter).await;

    let absent = result_json(
        adapter
            .invoke(request("team_channel_read", json!({"channel":"reviews"})))
            .await
            .expect("older host"),
    );
    assert!(absent.get("post_capacity").is_none());
    assert!(absent.get("recovery_available").is_none());

    *read.lock().expect("read") = ReadChannelResponse {
        post_capacity: Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_LOW.into()),
        ..default_channel_read()
    };
    let low = result_json(
        adapter
            .invoke(request("team_channel_read", json!({"channel":"reviews"})))
            .await
            .expect("low"),
    );
    assert_eq!(low["post_capacity"], "low");
    assert!(low["posts"][0].get("post_capacity").is_none());

    *read.lock().expect("read") = ReadChannelResponse {
        joined: Some(false),
        posts: vec![],
        cursor: None,
        post_capacity: Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_AVAILABLE.into()),
        ..default_channel_read()
    };
    let contradiction = adapter
        .invoke(request("team_channel_read", json!({"channel":"reviews"})))
        .await
        .expect_err("capacity without join");
    assert_eq!(contradiction.code(), PeerMcpErrorCode::InvalidMetadata);
}

#[tokio::test]
async fn channel_read_projects_successor_and_rejects_open_or_self_links() {
    let channel = channel_backend(default_channel_list());
    let read = channel.read_response.clone();
    let adapter = team_adapter(Some(channel), None, None);
    bind(&adapter).await;

    let absent = result_json(
        adapter
            .invoke(request("team_channel_read", json!({"channel":"reviews"})))
            .await
            .expect("older host"),
    );
    assert!(absent.get("successor_channel_id").is_none());

    *read.lock().expect("read") = ReadChannelResponse {
        archived: Some(true),
        successor_channel_id: Some("reviews-2".into()),
        ..default_channel_read()
    };
    let member = result_json(
        adapter
            .invoke(request("team_channel_read", json!({"channel":"reviews"})))
            .await
            .expect("archived member"),
    );
    assert_eq!(member["successor_channel_id"], "reviews-2");

    *read.lock().expect("read") = ReadChannelResponse {
        joined: Some(false),
        archived: Some(true),
        cursor: None,
        posts: vec![],
        successor_channel_id: Some("reviews-2".into()),
        ..default_channel_read()
    };
    let outsider = result_json(
        adapter
            .invoke(request("team_channel_read", json!({"channel":"reviews"})))
            .await
            .expect("archived nonmember"),
    );
    assert_eq!(outsider["joined"], false);
    assert_eq!(outsider["successor_channel_id"], "reviews-2");

    *read.lock().expect("read") = ReadChannelResponse {
        successor_channel_id: Some("reviews-2".into()),
        ..default_channel_read()
    };
    let open = adapter
        .invoke(request("team_channel_read", json!({"channel":"reviews"})))
        .await
        .expect_err("successor on open channel");
    assert_eq!(open.code(), PeerMcpErrorCode::InvalidMetadata);

    *read.lock().expect("read") = ReadChannelResponse {
        archived: Some(true),
        successor_channel_id: Some("reviews".into()),
        ..default_channel_read()
    };
    let self_link = adapter
        .invoke(request("team_channel_read", json!({"channel":"reviews"})))
        .await
        .expect_err("self successor");
    assert_eq!(self_link.code(), PeerMcpErrorCode::InvalidMetadata);
}

#[tokio::test]
async fn channel_read_projects_recovery_available_and_rejects_headroom() {
    let channel = channel_backend(default_channel_list());
    let read = channel.read_response.clone();
    let adapter = team_adapter(Some(channel), None, None);
    bind(&adapter).await;

    let absent = result_json(
        adapter
            .invoke(request("team_channel_read", json!({"channel":"reviews"})))
            .await
            .expect("older host"),
    );
    assert!(absent.get("recovery_available").is_none());

    *read.lock().expect("read") = ReadChannelResponse {
        revision: Some(4096),
        cursor: Some(4096),
        posts: vec![],
        post_capacity: Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_EXHAUSTED.into()),
        recovery_available: Some(true),
        ..default_channel_read()
    };
    let recovered = result_json(
        adapter
            .invoke(request("team_channel_read", json!({"channel":"reviews"})))
            .await
            .expect("recovery"),
    );
    assert_eq!(recovered["recovery_available"], true);
    assert_eq!(recovered["post_capacity"], "exhausted");

    *read.lock().expect("read") = ReadChannelResponse {
        revision: Some(4096),
        cursor: Some(4096),
        posts: vec![],
        post_capacity: Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_AVAILABLE.into()),
        recovery_available: Some(true),
        ..default_channel_read()
    };
    let headroom = adapter
        .invoke(request("team_channel_read", json!({"channel":"reviews"})))
        .await
        .expect_err("recovery with headroom");
    assert_eq!(headroom.code(), PeerMcpErrorCode::InvalidMetadata);

    *read.lock().expect("read") = ReadChannelResponse {
        revision: Some(4095),
        cursor: Some(4095),
        posts: vec![],
        post_capacity: Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_EXHAUSTED.into()),
        recovery_available: Some(true),
        ..default_channel_read()
    };
    let early = adapter
        .invoke(request("team_channel_read", json!({"channel":"reviews"})))
        .await
        .expect_err("recovery before limit");
    assert_eq!(early.code(), PeerMcpErrorCode::InvalidMetadata);
}

#[tokio::test]
async fn job_tools_use_trusted_scope_and_reject_actor_overrides() {
    let job = JobBackend {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let calls = job.calls.clone();
    let adapter = team_adapter(None, None, Some(job));
    bind(&adapter).await;
    for name in ["team_job_get", "team_job_submit_step_result", "team_job_submit_review"] {
        let tool = ServerHandler::get_tool(&adapter, name).expect(name);
        assert_eq!(tool.input_schema.get("additionalProperties"), Some(&json!(false)));
        for field in ["caller", "actor", "sender", "project", "team", "tenant", "connection"] {
            assert!(
                tool.input_schema["properties"].get(field).is_none(),
                "{name} exposes {field}"
            );
        }
    }
    assert!(ServerHandler::get_tool(&adapter, "team_channel_read").is_none());
    assert!(ServerHandler::get_tool(&adapter, "team_work_get").is_none());

    let page = result_json(
        adapter
            .invoke(request("team_job_get", json!({"job":"checkout-verify"})))
            .await
            .expect("get"),
    );
    assert_eq!(page["job_id"], "checkout-verify");
    assert_eq!(page["revision"], 2);
    assert_eq!(page["steps"][0]["step_id"], "implement");

    assert!(
        adapter
            .invoke(request(
                "team_job_submit_step_result",
                json!({
                    "job":"checkout-verify",
                    "revision":2,
                    "step_id":"implement",
                    "result_id":"result-1",
                    "evidence_ref":"report-1",
                    "caller":"intruder"
                }),
            ))
            .await
            .is_err()
    );
    assert!(
        adapter
            .invoke(request(
                "team_job_submit_review",
                json!({
                    "job":"checkout-verify",
                    "revision":3,
                    "panel_id":"review",
                    "review_id":"approve-1",
                    "evidence_ref":"notes-1",
                    "actor":"intruder"
                }),
            ))
            .await
            .is_err()
    );
    let rejected = adapter
        .invoke(request(
            "team_job_submit_step_result",
            json!({
                "job":"checkout-verify",
                "revision":0,
                "step_id":"implement",
                "result_id":"result-1",
                "evidence_ref":"must-not-leak"
            }),
        ))
        .await
        .expect_err("revision");
    assert_eq!(rejected.code(), PeerMcpErrorCode::InvalidArguments);

    result_json(
        adapter
            .invoke(request(
                "team_job_submit_step_result",
                json!({
                    "job":"checkout-verify",
                    "revision":2,
                    "step_id":"implement",
                    "result_id":"result-1",
                    "evidence_ref":"report-1"
                }),
            ))
            .await
            .expect("step"),
    );
    result_json(
        adapter
            .invoke(request(
                "team_job_submit_review",
                json!({
                    "job":"checkout-verify",
                    "revision":3,
                    "panel_id":"review",
                    "review_id":"approve-1",
                    "evidence_ref":"notes-1"
                }),
            ))
            .await
            .expect("review"),
    );

    let recorded = calls.lock().expect("calls");
    assert_eq!(recorded.len(), 3);
    let JobCall::Get(get) = &recorded[0] else {
        panic!("expected get");
    };
    assert_eq!(get.project_id.as_option().map(|id| id.value.as_str()), Some("shop"));
    assert_eq!(
        get.team_id.as_option().and_then(|id| id.value.as_deref()),
        Some("checkout")
    );
    assert_eq!(get.job_id.as_deref(), Some("checkout-verify"));
    let JobCall::SubmitStepResult(step) = &recorded[1] else {
        panic!("expected step");
    };
    assert_eq!(step.step_id.as_deref(), Some("implement"));
    assert_eq!(step.result_id.as_deref(), Some("result-1"));
    let JobCall::SubmitReview(review) = &recorded[2] else {
        panic!("expected review");
    };
    assert_eq!(review.panel_id.as_deref(), Some("review"));
    assert_eq!(review.review_id.as_deref(), Some("approve-1"));
}

#[test]
fn team_channel_errors_omit_source_text_from_display() {
    let error = PeerMcpError::TeamChannel(Box::new(std::io::Error::other("secret-channel-body")));
    assert!(!format!("{error:?}").contains("secret-channel-body"));
    assert_eq!(error.code(), PeerMcpErrorCode::TeamChannel);
}

#[tokio::test]
async fn served_team_errors_redact_post_text_and_backend_sources() {
    let adapter = team_adapter(
        Some(channel_backend(default_channel_list())),
        None,
        Some(JobBackend { calls: Arc::default() }),
    );
    bind(&adapter).await;
    let (server_transport, client_transport) = tokio::io::duplex(32 * 1024);
    let server = tokio::spawn(async move {
        adapter
            .serve(server_transport)
            .await
            .expect("server")
            .waiting()
            .await
            .expect("shutdown")
    });
    let client = ().serve(client_transport).await.expect("client");
    for (call, code) in [
        (
            request(
                "team_job_submit_step_result",
                json!({
                    "job":"checkout-verify","revision":0,"step_id":"implement","result_id":"result-1","evidence_ref":"must-not-leak"
                }),
            ),
            PeerMcpErrorCode::InvalidArguments,
        ),
        (
            request("team_job_get", json!({"job":"unavailable"})),
            PeerMcpErrorCode::TeamJob,
        ),
        (
            request(
                "team_channel_post",
                json!({
                    "channel":"reviews","revision":0,"request_id":"review-2","text":"must-not-leak"
                }),
            ),
            PeerMcpErrorCode::InvalidArguments,
        ),
        (
            request("team_channel_read", json!({"channel":"unavailable"})),
            PeerMcpErrorCode::TeamChannel,
        ),
    ] {
        let result = serde_json::to_value(client.call_tool(call).await.expect("served result")).expect("wire JSON");
        assert_eq!(result["isError"], true);
        assert_eq!(result["structuredContent"], json!({"code":code}));
        let rendered = result.to_string();
        assert!(!rendered.contains("must-not-leak"));
        assert!(!rendered.contains("secret-channel-body"));
        assert!(!rendered.contains("secret-job-body"));
    }
    client.cancel().await.expect("close client");
    server.await.expect("server task");
}

#[test]
fn team_job_errors_omit_source_text_from_display() {
    let error = PeerMcpError::TeamJob(Box::new(std::io::Error::other("secret-job-body")));
    assert!(!format!("{error:?}").contains("secret-job-body"));
    assert_eq!(error.code(), PeerMcpErrorCode::TeamJob);
}
