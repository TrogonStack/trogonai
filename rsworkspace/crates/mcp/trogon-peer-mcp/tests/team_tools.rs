#![allow(clippy::expect_used, clippy::panic)]

use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use rmcp::model::CallToolRequestParams;
use rmcp::{ServerHandler, ServiceExt};
use serde_json::{Value, json};
use trogon_peer_mcp::{
    AcknowledgePeerBatch, ConnectorConfigInput, DetachPeer, EnrollPeer, HeartbeatPeer, PeerMcp, PeerMcpError,
    PeerMcpErrorCode, PreparePeerBatch, ReadPeerMessageStatus, ReadPeerRoster, SendPeerMessage, TeamChannelBackend,
    TeamProjectScope, TeamToolHost, TeamTools, TeamWorkBackend,
};
use trogonai_proto::peers::v1alpha1 as v1;
use trogonai_proto::teams::{
    AdvanceReaderCursorRequest, AdvanceReaderCursorResponse, ClaimWorkRequest, ClaimWorkResponse, CompleteWorkRequest,
    CompleteWorkResponse, GetWorkRequest, GetWorkResponse, JoinChannelRequest, JoinChannelResponse,
    LeaveChannelRequest, LeaveChannelResponse, PostToChannelRequest, PostToChannelResponse, ReadChannelRequest,
    ReadChannelResponse, RenewWorkRequest, RenewWorkResponse, WorkView,
};

#[derive(Clone, Debug, PartialEq)]
enum ChannelCall {
    Read(ReadChannelRequest),
    Join(JoinChannelRequest),
    Leave(LeaveChannelRequest),
    MarkRead(AdvanceReaderCursorRequest),
    Post(PostToChannelRequest),
}

#[derive(Clone, Debug, PartialEq)]
enum WorkCall {
    Get(GetWorkRequest),
    Claim(ClaimWorkRequest),
    Renew(RenewWorkRequest),
    Complete(CompleteWorkRequest),
}

#[derive(Clone)]
struct ChannelBackend {
    calls: Arc<Mutex<Vec<ChannelCall>>>,
}

#[derive(Clone)]
struct WorkBackend {
    calls: Arc<Mutex<Vec<WorkCall>>>,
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
        Ok(ReadChannelResponse {
            revision: Some(2),
            joined: Some(true),
            archived: Some(false),
            cursor: Some(1),
            posts: vec![trogonai_proto::teams::ChannelPost {
                revision: Some(2),
                message_id: Some("msg-1".into()),
                sender: Some("agent:quinn".into()),
                text: Some("secret-channel-body".into()),
                reply_to: None,
                mentions: vec!["agent:remy".into()],
            }],
        })
    }
}

impl TeamWorkBackend for WorkBackend {
    type Error = Infallible;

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
        claim_budget: Some(3),
        claim_expires_at_ms: Some(1_700_000_000_000),
        result_id: None,
        result_correlation_id: None,
        result_evidence_ref: None,
    }
}

fn team_adapter(
    channel: Option<ChannelBackend>,
    work: Option<WorkBackend>,
) -> PeerMcp<PeerBackend, TeamTools<ChannelBackend, WorkBackend>> {
    PeerMcp::with_team(PeerBackend, config(), TeamTools::new(scope(), channel, work)).expect("config")
}

#[tokio::test]
async fn peer_defaults_omit_team_tools_until_opted_in() {
    let adapter = PeerMcp::new(PeerBackend, config()).expect("config");
    for name in [
        "team_channel_read",
        "team_channel_post",
        "team_work_get",
        "team_work_complete",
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
    let channel = ChannelBackend {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let calls = channel.calls.clone();
    let adapter = team_adapter(Some(channel), None);
    bind(&adapter).await;
    for name in [
        "team_channel_read",
        "team_channel_join",
        "team_channel_leave",
        "team_channel_mark_read",
        "team_channel_post",
    ] {
        let tool = ServerHandler::get_tool(&adapter, name).expect(name);
        assert_eq!(tool.input_schema.get("additionalProperties"), Some(&json!(false)));
        for field in ["caller", "actor", "sender", "project", "team", "tenant", "connection"] {
            assert!(
                tool.input_schema["properties"].get(field).is_none(),
                "{name} exposes {field}"
            );
        }
    }
    assert!(ServerHandler::get_tool(&adapter, "team_work_get").is_none());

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
        assert_eq!(recorded.len(), 4);
        let ChannelCall::Read(read) = &recorded[0] else {
            panic!("expected read");
        };
        assert_eq!(read.project_id.as_option().map(|id| id.value.as_str()), Some("shop"));
        assert_eq!(
            read.team_id.as_option().and_then(|id| id.value.as_deref()),
            Some("checkout")
        );
        assert_eq!(read.channel_id.as_deref(), Some("reviews"));
        assert_eq!(read.limit, Some(16));
        let ChannelCall::Post(post) = &recorded[2] else {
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
    assert_eq!(calls.lock().expect("calls").len(), 4);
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
    let work = WorkBackend {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let calls = work.calls.clone();
    let adapter = team_adapter(None, Some(work));
    bind(&adapter).await;
    for name in [
        "team_work_get",
        "team_work_claim",
        "team_work_renew",
        "team_work_complete",
    ] {
        let tool = ServerHandler::get_tool(&adapter, name).expect(name);
        for field in ["caller", "actor", "sender", "project", "team", "tenant", "connection"] {
            assert!(
                tool.input_schema["properties"].get(field).is_none(),
                "{name} exposes {field}"
            );
        }
    }
    assert!(ServerHandler::get_tool(&adapter, "team_channel_read").is_none());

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
    assert_eq!(recorded.len(), 4);
    let WorkCall::Claim(claim) = &recorded[1] else {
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
async fn channel_read_does_not_advance_cursor() {
    let channel = ChannelBackend {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let calls = channel.calls.clone();
    let adapter = team_adapter(Some(channel), None);
    bind(&adapter).await;
    adapter
        .invoke(request("team_channel_read", json!({"channel":"reviews"})))
        .await
        .expect("read");
    let recorded = calls.lock().expect("calls");
    assert!(matches!(recorded.as_slice(), [ChannelCall::Read(_)]));
    assert!(!recorded.iter().any(|call| matches!(call, ChannelCall::MarkRead(_))));
}

#[test]
fn team_channel_errors_omit_source_text_from_display() {
    let error = PeerMcpError::TeamChannel(Box::new(std::io::Error::other("secret-channel-body")));
    assert!(!format!("{error:?}").contains("secret-channel-body"));
    assert_eq!(error.code(), PeerMcpErrorCode::TeamChannel);
}

#[tokio::test]
async fn served_team_errors_redact_post_text_and_backend_sources() {
    let adapter = team_adapter(Some(ChannelBackend { calls: Arc::default() }), None);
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
    }
    client.cancel().await.expect("close client");
    server.await.expect("server task");
}
