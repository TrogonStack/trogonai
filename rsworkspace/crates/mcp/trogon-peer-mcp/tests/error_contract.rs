#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::future::{Future as _, poll_fn};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParams;
use serde_json::{Value, json};
use trogon_peer_mcp::{ConnectorConfigInput, EnrollPeer, PeerMcp, PeerMcpError, PeerMcpErrorCode, PreparePeerBatch};
use trogonai_proto::peers::v1alpha1 as v1;

#[derive(Clone, Copy)]
enum Work {
    Ready,
    Fail,
    Pending,
    Delay(Duration),
    Until(tokio::time::Instant),
}

#[derive(Debug, thiserror::Error)]
#[error("untrusted_backend_source_content")]
struct BackendError;

impl Work {
    async fn run(self) -> Result<(), BackendError> {
        match self {
            Self::Ready => Ok(()),
            Self::Fail => Err(BackendError),
            Self::Pending => std::future::pending().await,
            Self::Delay(delay) => {
                tokio::time::sleep(delay).await;
                Ok(())
            }
            Self::Until(instant) => {
                tokio::time::sleep_until(instant).await;
                Ok(())
            }
        }
    }
}

#[derive(Clone)]
struct Backend {
    enroll_work: Arc<Mutex<Work>>,
    prepare_work: Arc<Mutex<Work>>,
    enrollments: Arc<Mutex<Vec<v1::EnrollRequest>>>,
    preparations: Arc<Mutex<Vec<v1::PrepareBatchRequest>>>,
    enrollment: v1::EnrollResponse,
    detach_work: Work,
}

impl Backend {
    fn new(enroll_work: Work, prepare_work: Work) -> Self {
        Self {
            enroll_work: Arc::new(Mutex::new(enroll_work)),
            prepare_work: Arc::new(Mutex::new(prepare_work)),
            enrollments: Arc::default(),
            preparations: Arc::default(),
            enrollment: serde_json::from_value(json!({
                "peerId":"b".repeat(64),
                "attachment": {
                    "attachmentRef":{"peerId":"b".repeat(64),"connectorId":"connector_b","generation":1},
                    "status":"ATTACHMENT_STATUS_ATTACHED",
                    "observedAt":"2026-11-02T12:00:00Z", "expiresAt":"2026-11-02T12:00:10Z"
                }
            }))
            .expect("enrollment fixture"),
            detach_work: Work::Fail,
        }
    }
}

impl EnrollPeer for Backend {
    type Error = BackendError;

    async fn enroll(&self, request: v1::EnrollRequest) -> Result<v1::EnrollResponse, Self::Error> {
        self.enrollments.lock().expect("enrollments").push(request);
        let work = *self.enroll_work.lock().expect("enroll work");
        work.run().await?;
        Ok(self.enrollment.clone())
    }
}

impl PreparePeerBatch for Backend {
    type Error = BackendError;

    async fn prepare_batch(&self, request: v1::PrepareBatchRequest) -> Result<v1::PrepareBatchResponse, Self::Error> {
        self.preparations.lock().expect("preparations").push(request);
        let work = *self.prepare_work.lock().expect("prepare work");
        work.run().await?;
        Ok(Default::default())
    }
}

impl trogon_peer_mcp::ReadPeerRoster for Backend {
    type Error = BackendError;
    async fn roster(&self, _request: v1::RosterRequest) -> Result<v1::RosterResponse, Self::Error> {
        Err(BackendError)
    }
}

impl trogon_peer_mcp::SendPeerMessage for Backend {
    type Error = BackendError;
    async fn send(&self, _request: v1::SendRequest) -> Result<v1::SendResponse, Self::Error> {
        Err(BackendError)
    }
}

impl trogon_peer_mcp::ReadPeerMessageStatus for Backend {
    type Error = BackendError;
    async fn status(&self, _request: v1::StatusRequest) -> Result<v1::StatusResponse, Self::Error> {
        Err(BackendError)
    }
}

impl trogon_peer_mcp::AcknowledgePeerBatch for Backend {
    type Error = BackendError;
    async fn acknowledge_batch(
        &self,
        _request: v1::AcknowledgeBatchRequest,
    ) -> Result<v1::AcknowledgeBatchResponse, Self::Error> {
        Err(BackendError)
    }
}

impl trogon_peer_mcp::HeartbeatPeer for Backend {
    type Error = BackendError;
    async fn heartbeat(&self, _request: v1::HeartbeatRequest) -> Result<v1::HeartbeatResponse, Self::Error> {
        Err(BackendError)
    }
}

impl trogon_peer_mcp::DetachPeer for Backend {
    type Error = BackendError;
    async fn detach(&self, _request: v1::DetachRequest) -> Result<v1::DetachResponse, Self::Error> {
        self.detach_work.run().await?;
        Err(BackendError)
    }
}

fn adapter(backend: Backend) -> PeerMcp<Backend> {
    PeerMcp::new(
        backend,
        ConnectorConfigInput {
            installation_id: "installation_b".into(),
            connector_id: "connector_b".into(),
            collaboration_ref: "collaboration_a".into(),
            display_name: "reviewer".into(),
        },
    )
    .expect("config")
}

fn request(name: &str, arguments: Value) -> CallToolRequestParams {
    serde_json::from_value(json!({"name":name, "arguments":arguments})).expect("request")
}

fn prompt(session: &str) -> CallToolRequestParams {
    request(
        "peer_prompt_hook",
        json!({
            "session_id":session, "prompt_id":"stable_prompt", "hook_event_name":"UserPromptSubmit"
        }),
    )
}

async fn served(backend: Backend, requests: Vec<CallToolRequestParams>) -> Vec<Value> {
    let (server_transport, client_transport) = tokio::io::duplex(32 * 1024);
    let server = tokio::spawn(async move {
        adapter(backend)
            .serve(server_transport)
            .await
            .expect("server")
            .waiting()
            .await
            .expect("shutdown")
    });
    let client = ().serve(client_transport).await.expect("client");
    let mut results = Vec::new();
    for request in requests {
        results.push(serde_json::to_value(client.call_tool(request).await.expect("tool result")).expect("wire JSON"));
    }
    client.cancel().await.expect("close client");
    server.await.expect("server task");
    results
}

fn assert_code(result: &Value, code: &str) {
    assert_eq!(result["isError"], true);
    assert_eq!(result["structuredContent"], json!({"code":code}));
    let rendered = result.to_string();
    for private in ["untrusted_backend_source_content", "untrusted_argument_content"] {
        assert!(!rendered.contains(private), "served result exposed untrusted content");
    }
}

#[tokio::test]
async fn served_codes_distinguish_typed_failures_with_the_same_safe_message() {
    let results = served(
        Backend::new(Work::Ready, Work::Ready),
        vec![
            request(
                "peer_prompt_hook",
                json!({"session_id":{"untrusted_argument_content":true}}),
            ),
            prompt(""),
        ],
    )
    .await;
    assert_eq!(results[0]["content"], results[1]["content"]);
    assert_code(&results[0], "invalid_arguments");
    assert_code(&results[1], "invalid_host_identity");

    let enroll = served(Backend::new(Work::Fail, Work::Ready), vec![prompt("native_b")]).await;
    let prepare = served(Backend::new(Work::Ready, Work::Fail), vec![prompt("native_b")]).await;
    assert_eq!(enroll[0]["content"], prepare[0]["content"]);
    assert_code(&enroll[0], "enroll");
    assert_code(&prepare[0], "prepare");

    let mut missing = Backend::new(Work::Ready, Work::Ready);
    missing.enrollment.peer_id = None;
    let mut invalid = missing.clone();
    invalid.enrollment.peer_id = Some("untrusted_backend_source_content".into());
    let missing = served(missing, vec![prompt("native_b")]).await;
    let invalid = served(invalid, vec![prompt("native_b")]).await;
    assert_eq!(missing[0]["content"], invalid[0]["content"]);
    assert_code(&missing[0], "invalid_enrollment");
    assert_code(&invalid[0], "invalid_enrollment_identity");
}

#[tokio::test(start_paused = true)]
async fn served_failed_reenrollment_reports_uncertainty_without_losing_the_reserved_session() {
    for failed_work in [Work::Fail, Work::Pending] {
        let backend = Backend::new(Work::Ready, Work::Ready);
        let observed = backend.clone();
        let (server_transport, client_transport) = tokio::io::duplex(32 * 1024);
        let server = tokio::spawn(async move {
            adapter(backend)
                .serve(server_transport)
                .await
                .expect("server")
                .waiting()
                .await
                .expect("shutdown")
        });
        let client = ().serve(client_transport).await.expect("client");
        let roster = || request("peer_roster", json!({}));
        let result = client.call_tool(roster()).await.expect("unbound roster");
        assert_code(&serde_json::to_value(result).expect("wire JSON"), "unbound");
        let first = client.call_tool(prompt("native_b")).await.expect("initial hook");
        assert_ne!(serde_json::to_value(first).expect("wire JSON")["isError"], true);

        *observed.enroll_work.lock().expect("enroll work") = failed_work;
        let failed = client.call_tool(prompt("native_b")).await.expect("failed hook");
        let failed = serde_json::to_value(failed).expect("wire JSON");
        assert_code(
            &failed,
            if matches!(failed_work, Work::Fail) {
                "enroll"
            } else {
                "prompt_deadline"
            },
        );
        for (name, arguments) in [
            ("peer_roster", json!({})),
            (
                "peer_send",
                json!({"recipient_peer_id":"a".repeat(64),"idempotency_key":"stable_key","text":"body"}),
            ),
            ("peer_status", json!({"idempotency_key":"stable_key"})),
            ("peer_acknowledge_batch", json!({"batch_id":"batch_1"})),
        ] {
            let result = client
                .call_tool(request(name, arguments))
                .await
                .expect("suspended model tool");
            let result = serde_json::to_value(result).expect("wire JSON");
            assert_code(&result, "enrollment_uncertain");
            assert_eq!(
                result["content"][0]["text"],
                "Peer enrollment is unconfirmed; lease expiry remains the fallback."
            );
        }
        let changed = client
            .call_tool(prompt("native_other"))
            .await
            .expect("reserved session");
        assert_code(
            &serde_json::to_value(changed).expect("wire JSON"),
            "native_session_changed",
        );
        assert_eq!(observed.enrollments.lock().expect("enrollments").len(), 2);
        assert_eq!(observed.preparations.lock().expect("preparations").len(), 1);

        *observed.enroll_work.lock().expect("enroll work") = Work::Ready;
        let retried = client.call_tool(prompt("native_b")).await.expect("same-session retry");
        assert_ne!(serde_json::to_value(retried).expect("wire JSON")["isError"], true);
        let result = client.call_tool(roster()).await.expect("resumed roster");
        assert_code(&serde_json::to_value(result).expect("wire JSON"), "roster");
        assert_eq!(observed.preparations.lock().expect("preparations").len(), 2);
        client.cancel().await.expect("close client");
        server.await.expect("server task");
    }
}

#[tokio::test(start_paused = true)]
async fn served_prompt_deadline_has_a_safe_stable_code() {
    let result = served(Backend::new(Work::Pending, Work::Ready), vec![prompt("native_b")]).await;
    assert_code(&result[0], "prompt_deadline");
    assert_eq!(
        result[0]["content"][0]["text"],
        "Peer hook deadline elapsed; retry the same prompt identity. Remote outcome is uncertain."
    );
}

#[tokio::test(start_paused = true)]
async fn served_codes_distinguish_model_and_detach_failures_without_source_content() {
    let detach = || {
        request(
            "peer_detach_hook",
            json!({"session_id":"native_b","hook_event_name":"SessionEnd"}),
        )
    };
    let results = served(
        Backend::new(Work::Ready, Work::Ready),
        vec![
            prompt("native_b"),
            request("peer_roster", json!({})),
            request("peer_status", json!({"idempotency_key":"stable_key"})),
            request(
                "peer_send",
                json!({"recipient_peer_id":"a".repeat(64),"idempotency_key":"stable_key","text":"body"}),
            ),
            request("peer_acknowledge_batch", json!({"batch_id":"batch_1"})),
            detach(),
            prompt("native_b"),
        ],
    )
    .await;
    assert_eq!(results[1]["content"], results[2]["content"]);
    for (result, code) in results[1..]
        .iter()
        .zip(["roster", "status", "send", "unknown_batch", "detach", "detached"])
    {
        assert_code(result, code);
    }
    let mut backend = Backend::new(Work::Ready, Work::Ready);
    backend.detach_work = Work::Pending;
    let results = served(backend, vec![prompt("native_b"), detach()]).await;
    assert_code(&results[1], "detach_deadline");
    let results = served(
        Backend::new(Work::Pending, Work::Ready),
        vec![prompt("native_b"), detach()],
    )
    .await;
    assert_code(&results[1], "enrollment_uncertain");
}

#[tokio::test(start_paused = true)]
async fn prompt_deadline_bounds_pending_backend_and_preserves_identity_for_retry() {
    for (enroll_work, prepare_work) in [(Work::Pending, Work::Ready), (Work::Ready, Work::Pending)] {
        let backend = Backend::new(enroll_work, prepare_work);
        let connector = adapter(backend.clone());
        let started = tokio::time::Instant::now();
        let outcome = tokio::time::timeout(Duration::from_millis(2100), connector.invoke(prompt("native_b")))
            .await
            .expect("connector must enforce its own total deadline");
        assert!(outcome.is_err());
        assert_eq!(started.elapsed(), Duration::from_secs(2));
        assert!(matches!(
            connector.invoke(prompt("native_other")).await,
            Err(trogon_peer_mcp::PeerMcpError::NativeSessionChanged)
        ));
        *backend.enroll_work.lock().expect("enroll work") = Work::Ready;
        *backend.prepare_work.lock().expect("prepare work") = Work::Ready;
        connector.invoke(prompt("native_b")).await.expect("retry");
        let enrollments = backend.enrollments.lock().expect("enrollments");
        assert_eq!(enrollments.len(), 2);
        assert_eq!(enrollments[0], enrollments[1]);
        let preparations = backend.preparations.lock().expect("preparations");
        if preparations.len() == 2 {
            assert_eq!(preparations[0], preparations[1]);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn prompt_deadline_is_one_total_budget_for_enrollment_and_preparation() {
    let connector = adapter(Backend::new(
        Work::Delay(Duration::from_millis(1500)),
        Work::Delay(Duration::from_millis(1500)),
    ));
    let started = tokio::time::Instant::now();
    let outcome = connector.invoke(prompt("native_b")).await;
    assert!(outcome.is_err(), "backend steps must share the hook budget");
    assert_eq!(started.elapsed(), Duration::from_secs(2));
}

#[tokio::test(start_paused = true)]
async fn prompt_deadline_includes_lock_wait_without_starting_more_backend_work() {
    let backend = Backend::new(Work::Pending, Work::Ready);
    let connector = adapter(backend.clone());
    let mut first = Box::pin(connector.invoke(prompt("native_b")));
    poll_fn(|context| {
        assert!(first.as_mut().poll(context).is_pending());
        Poll::Ready(())
    })
    .await;
    assert_eq!(backend.enrollments.lock().expect("enrollments").len(), 1);
    let started = tokio::time::Instant::now();
    let outcome = tokio::time::timeout(Duration::from_millis(2100), connector.invoke(prompt("native_b")))
        .await
        .expect("connector deadline must include the binding lock wait");
    assert!(outcome.is_err());
    assert_eq!(started.elapsed(), Duration::from_secs(2));
    assert_eq!(backend.enrollments.lock().expect("enrollments").len(), 1);
    assert!(backend.preparations.lock().expect("preparations").is_empty());
}

#[tokio::test(start_paused = true)]
async fn prompt_completion_at_the_total_deadline_keeps_the_completed_result() {
    let connector = adapter(Backend::new(
        Work::Ready,
        Work::Until(tokio::time::Instant::now() + Duration::from_secs(2)),
    ));
    let started = tokio::time::Instant::now();
    let result = connector.invoke(prompt("native_b")).await.expect("completed prompt");
    assert_eq!(started.elapsed(), Duration::from_secs(2));
    assert_ne!(result.is_error, Some(true));
}

#[test]
fn typed_error_codes_have_distinct_stable_wire_names_without_serializing_sources() {
    fn json_error() -> serde_json::Error {
        serde_json::from_value::<String>(json!({"untrusted_argument_content":true})).expect_err("invalid string")
    }
    let errors = [
        (
            PeerMcpError::RequestCancelled,
            PeerMcpErrorCode::RequestCancelled,
            "request_cancelled",
        ),
        (
            PeerMcpError::EnrollmentUncertain,
            PeerMcpErrorCode::EnrollmentUncertain,
            "enrollment_uncertain",
        ),
        (PeerMcpError::Detached, PeerMcpErrorCode::Detached, "detached"),
        (
            PeerMcpError::Detach(Box::new(BackendError)),
            PeerMcpErrorCode::Detach,
            "detach",
        ),
        (
            PeerMcpError::DetachDeadline,
            PeerMcpErrorCode::DetachDeadline,
            "detach_deadline",
        ),
        (
            PeerMcpError::OwnRecipient {
                own: trogon_peer::PeerId::parse("a".repeat(64)).expect("peer id"),
                recipients: trogon_peer_mcp::RecipientList::default(),
            },
            PeerMcpErrorCode::OwnRecipient,
            "own_recipient",
        ),
        (
            PeerMcpError::UnknownRecipient {
                recipient: trogon_peer::PeerId::parse("a".repeat(64)).expect("peer id"),
                recipients: trogon_peer_mcp::RecipientList::default(),
                source: Box::new(BackendError),
            },
            PeerMcpErrorCode::UnknownRecipient,
            "unknown_recipient",
        ),
        (
            PeerMcpError::UnknownBatch {
                requested: trogon_peer::BatchId::new("batch_1").expect("batch id"),
                waiting: None,
                source: Box::new(BackendError),
            },
            PeerMcpErrorCode::UnknownBatch,
            "unknown_batch",
        ),
        (
            PeerMcpError::InvalidMetadata,
            PeerMcpErrorCode::InvalidMetadata,
            "invalid_metadata",
        ),
        (
            PeerMcpError::MetadataEncoding(json_error()),
            PeerMcpErrorCode::MetadataEncoding,
            "metadata_encoding",
        ),
        (
            PeerMcpError::Acknowledge(Box::new(BackendError)),
            PeerMcpErrorCode::Acknowledge,
            "acknowledge",
        ),
        (
            PeerMcpError::Roster(Box::new(BackendError)),
            PeerMcpErrorCode::Roster,
            "roster",
        ),
        (
            PeerMcpError::Send(Box::new(BackendError)),
            PeerMcpErrorCode::Send,
            "send",
        ),
        (
            PeerMcpError::Status(Box::new(BackendError)),
            PeerMcpErrorCode::Status,
            "status",
        ),
        (
            PeerMcpError::PromptDeadline,
            PeerMcpErrorCode::PromptDeadline,
            "prompt_deadline",
        ),
        (PeerMcpError::Unbound, PeerMcpErrorCode::Unbound, "unbound"),
        (
            PeerMcpError::NativeSessionChanged,
            PeerMcpErrorCode::NativeSessionChanged,
            "native_session_changed",
        ),
        (
            PeerMcpError::InvalidArguments(json_error()),
            PeerMcpErrorCode::InvalidArguments,
            "invalid_arguments",
        ),
        (
            PeerMcpError::InvalidBatch(trogon_peer_context::PeerContextError::ContractViolation),
            PeerMcpErrorCode::InvalidBatch,
            "invalid_batch",
        ),
        (
            PeerMcpError::InvalidConfig(trogon_peer::PeerValueError::Empty),
            PeerMcpErrorCode::InvalidConfig,
            "invalid_config",
        ),
        (
            PeerMcpError::InvalidHostIdentity(trogon_peer::PeerValueError::Empty),
            PeerMcpErrorCode::InvalidHostIdentity,
            "invalid_host_identity",
        ),
        (
            PeerMcpError::InvalidEnrollment,
            PeerMcpErrorCode::InvalidEnrollment,
            "invalid_enrollment",
        ),
        (
            PeerMcpError::InvalidEnrollmentIdentity(trogon_peer::PeerValueError::InvalidPeerId),
            PeerMcpErrorCode::InvalidEnrollmentIdentity,
            "invalid_enrollment_identity",
        ),
        (
            PeerMcpError::UnsupportedTool,
            PeerMcpErrorCode::UnsupportedTool,
            "unsupported_tool",
        ),
        (
            PeerMcpError::RetryContentUnavailable,
            PeerMcpErrorCode::RetryContentUnavailable,
            "retry_content_unavailable",
        ),
        (PeerMcpError::Encode(json_error()), PeerMcpErrorCode::Encode, "encode"),
        (
            PeerMcpError::Enroll(Box::new(BackendError)),
            PeerMcpErrorCode::Enroll,
            "enroll",
        ),
        (
            PeerMcpError::Prepare(Box::new(BackendError)),
            PeerMcpErrorCode::Prepare,
            "prepare",
        ),
        (
            PeerMcpError::TeamChannel(Box::new(BackendError)),
            PeerMcpErrorCode::TeamChannel,
            "team_channel",
        ),
        (
            PeerMcpError::TeamWork(Box::new(BackendError)),
            PeerMcpErrorCode::TeamWork,
            "team_work",
        ),
        (
            PeerMcpError::TeamJob(Box::new(BackendError)),
            PeerMcpErrorCode::TeamJob,
            "team_job",
        ),
    ];
    let mut names = std::collections::BTreeSet::new();
    for (error, code, name) in errors {
        assert_eq!(error.code(), code);
        assert_eq!(serde_json::to_value(code).expect("serialized code"), json!(name));
        assert!(names.insert(name), "typed variants must have distinct codes");
    }
    let error = PeerMcpError::Enroll(Box::new(BackendError));
    assert!(
        std::error::Error::source(&error)
            .expect("retained source")
            .is::<BackendError>()
    );
}
