//! The worker against a real Board gateway and an agent served over ACP on
//! NATS: claim, prompt, permission, answer, and what happens to the task.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_nats::jetstream::provision::provision_selected_streams;
use acp_nats::nats::AcpStream;
use acp_nats::{AcpPrefix, AcpSessionId, AgentHandler, Bridge, ClientHandler, Config, NatsClientProxy, NatsConfig};
use acp_nats_agent::AgentSideNatsConnection;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    AuthenticateRequest, AuthenticateResponse, CancelNotification, ContentBlock, ContentChunk, Diff, InitializeRequest,
    InitializeResponse, LoadSessionRequest, LoadSessionResponse, NewSessionRequest, NewSessionResponse,
    PermissionOption, PermissionOptionKind, PromptRequest, PromptResponse, RequestPermissionOutcome,
    RequestPermissionRequest, ResourceLink, SessionNotification, SessionStatus, SessionStatusRequest,
    SessionStatusResponse, SessionUpdate, StopReason, Terminal, TextContent, ToolCall, ToolCallContent,
    ToolCallLocation, ToolCallUpdate, ToolCallUpdateFields, ToolKind,
};
use board_acp_worker::{
    BoardPermissionResponder, PermissionError, PermissionIdentity, PermissionPolicy, PermissionResponder, TaskClient,
    Turn, run_one,
};
use board_client::tasks::{self, RunTarget};
use board_client::trogonai::board::v1alpha1 as api;
use buffa::Message;
use tokio_util::sync::CancellationToken;
use trogon_nats::jetstream::NatsJetStreamClient;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::time::SystemClock;
use ulid::Ulid;

use support::{BoardFixture, board, board_with_router, expire_claim, ready_task, settings, thread, try_expire_claim};

#[path = "worker/live_probe_tests.rs"]
mod live_probe_tests;
#[path = "worker/live_run_tests.rs"]
mod live_run_tests;
#[path = "worker/permission_tests.rs"]
mod permission_tests;
mod support;

const WAIT: Duration = Duration::from_secs(10);

/// What the fake agent saw.
#[derive(Default)]
struct Seen {
    prompts: Mutex<Vec<String>>,
    /// The session each prompt arrived in, in order.
    sessions: Mutex<Vec<String>>,
    /// The operation id each prompt carried, in order.
    operations: Mutex<Vec<String>>,
    /// The sessions the agent opened, which it can load again.
    opened: Mutex<Vec<String>>,
    permission: Mutex<Option<RequestPermissionOutcome>>,
    cancelled: Mutex<Vec<String>>,
    /// Each session's ended turns, prompt and answer, which a load replays.
    history: Mutex<HashMap<String, Vec<(String, String)>>>,
    /// The operations whose turns ended, answered again without text as the
    /// harness does.
    ended: Mutex<HashSet<String>>,
    /// What `session/status` answers; none leaves it unsupported.
    status: Mutex<Option<SessionStatus>>,
    /// Whether `session/status` never answers, as a stalled agent.
    status_stalls: std::sync::atomic::AtomicBool,
    /// The sessions `session/status` was asked about, in order.
    statuses: Mutex<Vec<String>>,
}

/// An agent that asks one permission and answers from the prompt: a task
/// saying "silent" gets no text, one saying "hang" never ends its turn, and
/// one saying "busy" is first refused as another turn still running. A load
/// replays the session's ended turns, and a prompt naming an operation that
/// already ended gets its stop reason again without text.
struct FakeAgent {
    nats: async_nats::Client,
    prefix: AcpPrefix,
    seen: Arc<Seen>,
}

#[async_trait::async_trait]
impl AgentHandler for FakeAgent {
    async fn initialize(&self, args: InitializeRequest) -> agent_client_protocol::Result<InitializeResponse> {
        Ok(InitializeResponse::new(args.protocol_version))
    }
    async fn authenticate(&self, _: AuthenticateRequest) -> agent_client_protocol::Result<AuthenticateResponse> {
        Ok(AuthenticateResponse::new())
    }
    async fn new_session(&self, _: NewSessionRequest) -> agent_client_protocol::Result<NewSessionResponse> {
        let session = format!("s{}", Ulid::generate().to_string().to_lowercase());
        self.seen.opened.lock().unwrap().push(session.clone());
        Ok(NewSessionResponse::new(session))
    }
    async fn load_session(&self, args: LoadSessionRequest) -> agent_client_protocol::Result<LoadSessionResponse> {
        if self
            .seen
            .opened
            .lock()
            .unwrap()
            .contains(&args.session_id.0.to_string())
        {
            let session = AcpSessionId::new(&*args.session_id.0).unwrap();
            let client = NatsClientProxy::new(self.nats.clone(), session, self.prefix.clone(), WAIT);
            let turns = self
                .seen
                .history
                .lock()
                .unwrap()
                .get(&*args.session_id.0)
                .cloned()
                .unwrap_or_default();
            for (prompt, answer) in turns {
                for update in [
                    SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(prompt)))),
                    SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(answer)))),
                ] {
                    client
                        .session_notification(SessionNotification::new(args.session_id.clone(), update))
                        .await?;
                }
            }
            Ok(LoadSessionResponse::new())
        } else {
            Err(agent_client_protocol::Error::invalid_params())
        }
    }
    async fn prompt(&self, args: PromptRequest) -> agent_client_protocol::Result<PromptResponse> {
        let ContentBlock::Text(text) = &args.prompt[0] else {
            panic!("the worker sends text")
        };
        self.seen.prompts.lock().unwrap().push(text.text.clone());
        self.seen.sessions.lock().unwrap().push(args.session_id.0.to_string());
        let operation = args
            .meta
            .as_ref()
            .and_then(|meta| meta["trogonai"]["operationId"].as_str());
        self.seen
            .operations
            .lock()
            .unwrap()
            .push(operation.unwrap_or_default().to_owned());
        if operation.is_some_and(|operation| self.seen.ended.lock().unwrap().contains(operation)) {
            return Ok(PromptResponse::new(StopReason::EndTurn));
        }
        if text.text.contains("busy") && self.seen.prompts.lock().unwrap().len() == 1 {
            return Err(agent_client_protocol::Error::new(-32020, "Operation is active"));
        }
        let session = AcpSessionId::new(&*args.session_id.0).unwrap();
        let client = NatsClientProxy::new(self.nats.clone(), session, self.prefix.clone(), WAIT);
        if text.text.contains("hang") {
            std::future::pending::<()>().await;
        }
        if text.text.contains("report live run") {
            let terminal = ToolCallContent::Terminal(Terminal::new("term-7"));
            let diff = ToolCallContent::Diff(Diff::new("/workspace/guide.md", "Rollback"));
            let result = ContentBlock::ResourceLink(ResourceLink::new("Report", "https://example.org/report"));
            for update in [
                SessionUpdate::ToolCall(ToolCall::new("check", "Check the guide").content(vec![terminal])),
                SessionUpdate::ToolCall(ToolCall::new("edit", "Update the guide")),
                SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                    "edit",
                    ToolCallUpdateFields::new().content(vec![diff, result.into()]),
                )),
            ] {
                client
                    .session_notification(SessionNotification::new(args.session_id.clone(), update))
                    .await?;
            }
        }
        let ask = RequestPermissionRequest::new(
            args.session_id.clone(),
            ToolCallUpdate::new(
                "call-1",
                ToolCallUpdateFields::new()
                    .title("Update the rollback guide".to_owned())
                    .kind(ToolKind::Edit)
                    .locations(vec![ToolCallLocation::new("/workspace/guide.md").line(7_u32)]),
            ),
            vec![
                PermissionOption::new("yes", "Allow once", PermissionOptionKind::AllowOnce),
                PermissionOption::new("no", "Reject once", PermissionOptionKind::RejectOnce),
            ],
        );
        let answer = client.request_permission(ask).await?;
        *self.seen.permission.lock().unwrap() = Some(answer.outcome);
        let answer = if text.text.contains("silent") {
            ""
        } else {
            "The guide has a Rollback heading."
        };
        if !answer.is_empty() {
            let chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(answer)));
            client
                .session_notification(SessionNotification::new(
                    args.session_id.clone(),
                    SessionUpdate::AgentMessageChunk(chunk),
                ))
                .await?;
        }
        let reason = if text.text.contains("partial") {
            StopReason::MaxTokens
        } else {
            StopReason::EndTurn
        };
        self.seen
            .history
            .lock()
            .unwrap()
            .entry(args.session_id.0.to_string())
            .or_default()
            .push((text.text.clone(), answer.to_owned()));
        if let Some(operation) = operation {
            self.seen.ended.lock().unwrap().insert(operation.to_owned());
        }
        Ok(PromptResponse::new(reason))
    }
    async fn session_status(&self, args: SessionStatusRequest) -> agent_client_protocol::Result<SessionStatusResponse> {
        self.seen.statuses.lock().unwrap().push(args.session_id.0.to_string());
        if self.seen.status_stalls.load(std::sync::atomic::Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        let status = self.seen.status.lock().unwrap().clone();
        status
            .map(SessionStatusResponse::new)
            .ok_or_else(agent_client_protocol::Error::method_not_found)
    }
    async fn cancel(&self, args: CancelNotification) -> agent_client_protocol::Result<()> {
        self.seen.cancelled.lock().unwrap().push(args.session_id.0.to_string());
        Ok(())
    }
}

/// Serve the fake agent on a fresh NATS server and run `body` with a bridge
/// to it and the worker's client half.
async fn with_agent<F, Fut>(seen: Arc<Seen>, policy: PermissionPolicy, body: F)
where
    F: FnOnce(Arc<Bridge<async_nats::Client, SystemClock, NatsJetStreamClient>>, Arc<TaskClient>) -> Fut,
    Fut: Future<Output = ()>,
{
    with_client(seen, TaskClient::new(policy), body).await;
}

async fn with_client<F, Fut>(seen: Arc<Seen>, client: TaskClient, body: F)
where
    F: FnOnce(Arc<Bridge<async_nats::Client, SystemClock, NatsJetStreamClient>>, Arc<TaskClient>) -> Fut,
    Fut: Future<Output = ()>,
{
    let server = Box::pin(JetStreamTestServer::start()).await;
    let prefix = AcpPrefix::new(format!("w{}", Ulid::generate().to_string().to_lowercase())).unwrap();
    let js = server.jetstream().await;
    // The streams acp-host provisions; the global methods stay request/reply.
    let streams = [AcpStream::Commands, AcpStream::Responses, AcpStream::ClientOps];
    Box::pin(provision_selected_streams(
        &NatsJetStreamClient::new(js.clone()),
        &prefix,
        streams,
    ))
    .await
    .unwrap();
    let local = tokio::task::LocalSet::new();
    local
        .run_until(Box::pin(async {
            let agent = FakeAgent {
                nats: server.client().await,
                prefix: prefix.clone(),
                seen,
            };
            let (_conn, serve) =
                AgentSideNatsConnection::with_jetstream(agent, server.client().await, js, prefix.clone(), |fut| {
                    tokio::task::spawn_local(fut);
                });
            let serving = tokio::task::spawn_local(serve);
            let nats = server.client().await;
            let bridge = Arc::new(Bridge::new(
                nats.clone(),
                NatsJetStreamClient::new(server.jetstream().await),
                SystemClock,
                &opentelemetry::global::meter("board-acp-worker-test"),
                Config::new(prefix.clone(), NatsConfig::from_url(server.address())),
            ));
            let client = Arc::new(client);
            let client_task =
                tokio::task::spawn_local(acp_nats::client::run(nats.clone(), client.clone(), bridge.clone()));
            initialize(&bridge).await;
            Box::pin(body(bridge, client)).await;
            client_task.abort();
            serving.abort();
        }))
        .await;
}

/// Initialize the agent, waiting while its side is still subscribing.
async fn initialize(bridge: &Bridge<async_nats::Client, SystemClock, NatsJetStreamClient>) {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        match bridge.initialize(InitializeRequest::new(ProtocolVersion::V1)).await {
            Ok(_) => return,
            Err(error) if error.code == agent_client_protocol::ErrorCode::new(acp_nats::AGENT_UNAVAILABLE) => {
                assert!(tokio::time::Instant::now() < deadline, "agent never answered on NATS");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => panic!("initialize failed: {error}"),
        }
    }
}

#[tokio::test]
async fn a_ready_task_is_answered_by_the_agent_and_completed() {
    let fixture = board().await;
    let id = ready_task(&fixture, "Check the upgrade guide for a Rollback heading.").await;
    let seen = Arc::new(Seen::default());
    with_agent(seen.clone(), PermissionPolicy::Deny, |bridge, client| async move {
        let stop = CancellationToken::new();
        let settings = settings(&fixture, Duration::from_secs(3));
        let turn = run_one(&fixture.client, bridge.as_ref(), &client, &settings, &stop)
            .await
            .unwrap();
        assert_eq!(turn, Turn::Completed { task: id.clone() });
        let state = thread(&fixture, &id).await;
        assert_eq!(state.task.as_option().unwrap().state, "completed");
        let answers: Vec<_> = state
            .messages
            .iter()
            .filter_map(|message| message.content.as_option())
            .map(|content| content.markdown.as_str())
            .collect();
        assert!(answers.contains(&"The guide has a Rollback heading."), "{answers:?}");

        let idle = run_one(&fixture.client, bridge.as_ref(), &client, &settings, &stop)
            .await
            .unwrap();
        assert_eq!(idle, Turn::Idle);
    })
    .await;
    let prompts = seen.prompts.lock().unwrap();
    assert!(prompts[0].contains("Check the upgrade guide for a Rollback heading."));
    let outcome = seen.permission.lock().unwrap().take().unwrap();
    let RequestPermissionOutcome::Selected(selected) = outcome else {
        panic!("a deny policy still picks the reject option")
    };
    assert_eq!(selected.option_id.to_string(), "no");
}

// Live-run writes and renewals can race the answer. Intercept the actual
// result command regardless of how many other updates passed the gateway.
async fn result_request(request: axum::extract::Request) -> (axum::extract::Request, bool) {
    if !request.uri().path().ends_with("/ChangeTask") {
        return (request, false);
    }
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, 1024 * 1024).await.unwrap();
    let command = api::ChangeTaskRequest::decode(&mut bytes.as_ref()).unwrap();
    let result = matches!(
        command.action,
        Some(api::change_task_request::Action::CompleteWithReply(_))
    );
    (axum::extract::Request::from_parts(parts, bytes.into()), result)
}

#[tokio::test]
async fn worker_loss_after_first_result_write_leaves_one_answer_after_expiry() {
    // Hold the first successful result response at the gateway. Dropping run_one
    // here kills the worker before it can send any follow-up command.
    let (signal, committed) = tokio::sync::oneshot::channel();
    let signal = Arc::new(Mutex::new(Some(signal)));
    let fixture = Box::pin(board_with_router(|router| {
        router.layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let signal = signal.clone();
                async move {
                    let (request, result) = result_request(request).await;
                    let response = next.run(request).await;
                    if result && response.status().is_success() {
                        let first = signal.lock().unwrap().take();
                        if let Some(signal) = first {
                            signal.send(()).unwrap();
                            std::future::pending::<()>().await;
                        }
                    }
                    response
                }
            },
        ))
    }))
    .await;
    let id = ready_task(&fixture, "Check the guide").await;
    with_agent(Arc::new(Seen::default()), PermissionPolicy::Deny, |bridge, client| async move {
        let stop = CancellationToken::new();
        let settings = settings(&fixture, Duration::from_secs(60));
        tokio::select! {
            result = Box::pin(run_one(&fixture.client, bridge.as_ref(), &client, &settings, &stop)) => panic!("worker exited before interruption: {result:?}"),
            result = tokio::time::timeout(WAIT, committed) => result.expect("first result write").unwrap(),
        }
        let state = thread(&fixture, &id).await;
        if let Some(lease) = state.task.as_option().unwrap().lease.as_option() {
            Box::pin(expire_claim(&fixture, &id, lease)).await;
        }
        let recovered = run_one(&fixture.client, bridge.as_ref(), &client, &settings, &stop).await.unwrap();
        let state = thread(&fixture, &id).await;
        assert_eq!(state.task.as_option().unwrap().state, "completed");
        assert_eq!(state.messages.len(), 2, "expected the root and one answer");
        assert_eq!(state.messages[1].content.as_option().unwrap().markdown, "The guide has a Rollback heading.");
        assert_eq!(recovered, Turn::Idle);
    }).await;
}

/// Issue #2578. The agent ended the turn, but the worker was lost before it
/// posted the answer. The replacement's prompt names the same operation, so
/// the agent answers with the turn's end and no text; the answer is in the
/// history the session's load replays.
#[tokio::test]
async fn a_turn_that_ended_before_the_worker_was_lost_is_answered_from_the_history() {
    // Hold the answer before it reaches Board.
    let (signal, held) = tokio::sync::oneshot::channel();
    let signal = Arc::new(Mutex::new(Some(signal)));
    let fixture = Box::pin(board_with_router(|router| {
        router.layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let signal = signal.clone();
                async move {
                    let (request, result) = result_request(request).await;
                    if result {
                        let first = signal.lock().unwrap().take();
                        if let Some(signal) = first {
                            signal.send(()).unwrap();
                            std::future::pending::<()>().await;
                        }
                    }
                    next.run(request).await
                }
            },
        ))
    }))
    .await;
    let id = ready_task(&fixture, "Check the guide").await;
    let seen = Arc::new(Seen::default());
    with_agent(seen.clone(), PermissionPolicy::Deny, |bridge, client| Box::pin(async move {
        let stop = CancellationToken::new();
        let settings = settings(&fixture, Duration::from_secs(60));
        tokio::select! {
            result = Box::pin(run_one(&fixture.client, bridge.as_ref(), &client, &settings, &stop)) => panic!("the worker was not held: {result:?}"),
            result = tokio::time::timeout(WAIT, held) => result.expect("the worker posts its answer").unwrap(),
        }
        let state = thread(&fixture, &id).await;
        assert_eq!(state.messages.len(), 1, "the lost worker's answer never reached Board");
        let lease = state.task.as_option().unwrap().lease.as_option().unwrap().clone();
        Box::pin(expire_claim(&fixture, &id, &lease)).await;
        let recovered = run_one(&fixture.client, bridge.as_ref(), &client, &settings, &stop).await.unwrap();
        assert_eq!(recovered, Turn::Completed { task: id.clone() });
        let state = thread(&fixture, &id).await;
        assert_eq!(state.task.as_option().unwrap().state, "completed");
        assert_eq!(state.messages.len(), 2, "expected the root and one answer");
        assert_eq!(state.messages[1].content.as_option().unwrap().markdown, "The guide has a Rollback heading.");
    }))
    .await;
    let operations = seen.operations.lock().unwrap();
    assert_eq!(operations.len(), 2, "{operations:?}");
    assert_eq!(
        operations[0], operations[1],
        "the replacement retries the same operation"
    );
}

#[tokio::test]
async fn only_the_live_claim_can_complete_with_a_reply_and_retry_it() {
    let fixture = board().await;
    let id = ready_task(&fixture, "Check the guide").await;
    let claim = async |key: &str| {
        tasks::claim_task(
            &fixture.client,
            &fixture.board,
            RunTarget::Task(id.clone()),
            60_000,
            key,
        )
        .await
        .unwrap()
        .unwrap()
        .0
    };
    let lost = claim("lost").await;
    Box::pin(expire_claim(&fixture, &id, &lost.lease)).await;
    let winner = claim("takeover").await;
    assert!(winner.epoch() > lost.epoch());
    let complete = async |task: &tasks::HeldTask, text: &str| {
        tasks::complete_with_reply(&fixture.client, &fixture.board, task, text).await
    };
    assert!(complete(&lost, "stale").await.is_err());
    assert!(complete(&winner, "  ").await.is_err());
    let state = thread(&fixture, &id).await;
    assert_eq!(state.messages.len(), 1);
    assert_eq!(state.task.as_option().unwrap().state, "claimed");

    complete(&winner, "accepted").await.unwrap();
    complete(&winner, "accepted").await.unwrap();
    assert!(complete(&winner, "changed").await.is_err());
    assert!(complete(&lost, "late").await.is_err());
    let state = thread(&fixture, &id).await;
    assert_eq!(state.task.as_option().unwrap().state, "completed");
    assert_eq!(state.messages.len(), 2);
    assert_eq!(state.messages[1].content.as_option().unwrap().markdown, "accepted");
}

#[tokio::test]
async fn a_truncated_turn_keeps_its_partial_reply_and_fails_the_task() {
    let fixture = board().await;
    let id = ready_task(&fixture, "partial answer").await;
    with_agent(
        Arc::new(Seen::default()),
        PermissionPolicy::Deny,
        |bridge, client| async move {
            let turn = run_one(
                &fixture.client,
                bridge.as_ref(),
                &client,
                &settings(&fixture, Duration::from_secs(3)),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            assert!(matches!(turn, Turn::Failed { ref task, .. } if *task == id), "{turn:?}");
            let state = thread(&fixture, &id).await;
            assert_eq!(state.task.as_option().unwrap().state, "failed");
            assert!(state.task.as_option().unwrap().live_run.as_option().is_none());
            assert_eq!(state.messages.len(), 2);
            assert_eq!(
                state.messages[1].content.as_option().unwrap().markdown,
                "The guide has a Rollback heading."
            );
        },
    )
    .await;
}

#[tokio::test]
async fn a_turn_without_an_answer_fails_the_task() {
    let fixture = board().await;
    let id = ready_task(&fixture, "stay silent").await;
    let seen = Arc::new(Seen::default());
    with_agent(seen.clone(), PermissionPolicy::Allow, |bridge, client| async move {
        let stop = CancellationToken::new();
        let turn = run_one(
            &fixture.client,
            bridge.as_ref(),
            &client,
            &settings(&fixture, Duration::from_secs(3)),
            &stop,
        )
        .await
        .unwrap();
        assert!(matches!(turn, Turn::Failed { ref task, .. } if *task == id), "{turn:?}");
        let state = thread(&fixture, &id).await;
        assert_eq!(state.task.as_option().unwrap().state, "failed");
        assert!(state.task.as_option().unwrap().live_run.as_option().is_none());
    })
    .await;
    let outcome = seen.permission.lock().unwrap().take().unwrap();
    assert!(matches!(outcome, RequestPermissionOutcome::Selected(ref s) if s.option_id.to_string() == "yes"));
}

#[tokio::test]
async fn a_task_cancelled_mid_turn_stops_the_worker_and_the_agent() {
    let fixture = board().await;
    let id = ready_task(&fixture, "hang forever").await;
    let seen = Arc::new(Seen::default());
    let watched = seen.clone();
    with_agent(seen.clone(), PermissionPolicy::Deny, |bridge, client| async move {
        let seen = watched;
        let stop = CancellationToken::new();
        let settings = settings(&fixture, Duration::from_secs(3));
        let worker = run_one(&fixture.client, bridge.as_ref(), &client, &settings, &stop);
        let cancel = async {
            while seen.prompts.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let request = api::ChangeTaskRequest {
                board_id: fixture.board.clone(),
                task_id: id,
                action: Some(api::change_task_request::Action::Cancel(Default::default())),
                ..Default::default()
            };
            fixture.client.change_task(request).await.unwrap();
        };
        let (result, ()) = tokio::time::timeout(WAIT, async { tokio::join!(worker, cancel) })
            .await
            .expect("the worker notices the lost claim within a renewal");
        assert!(result.is_err());
        // The cancel is a command on the session's stream; give it time to land.
        tokio::time::timeout(WAIT, async {
            while seen.cancelled.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the worker cancels the agent's turn after losing the claim");
    })
    .await;
}

async fn pending_permission(fixture: &BoardFixture, id: &str) -> api::TaskPermission {
    loop {
        let state = thread(fixture, id).await;
        let task = state.task.as_option().unwrap();
        if let Some(permission) = task.permission.as_option() {
            assert_eq!(permission.epoch, task.lease.as_option().unwrap().epoch);
            assert!(!permission.request_id.is_empty());
            assert_ne!(permission.expires_at_ms, 0);
            assert_eq!(Some(permission.session.as_str()), task.session.as_deref());
            assert!(permission.response_option_id.is_empty());
            assert!(!permission.response_cancelled);
            return permission.clone();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn approve(fixture: &BoardFixture, id: &str, permission: &api::TaskPermission) -> api::ChangeTaskRequest {
    api::ChangeTaskRequest {
        board_id: fixture.board.clone(),
        task_id: id.to_owned(),
        action: Some(api::change_task_request::Action::AnswerPermission(Box::new(
            api::AnswerPermission {
                request_id: permission.request_id.clone(),
                epoch: permission.epoch,
                session: permission.session.clone(),
                tool_call: permission.tool_call.clone(),
                option_id: "yes".into(),
                ..Default::default()
            },
        ))),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_supervised_approval_reaches_the_waiting_acp_call() {
    let fixture = board().await;
    let id = ready_task(&fixture, "Check the guide and report live run details").await;
    let seen = Arc::new(Seen::default());
    let responder = BoardPermissionResponder::new(fixture.client.clone(), fixture.board.clone(), WAIT);
    let client = TaskClient::with_broker(PermissionPolicy::Deny, Arc::new(responder));
    with_client(seen.clone(), client, |bridge, client| {
        Box::pin(async move {
            let stop = CancellationToken::new();
            let settings = settings(&fixture, Duration::from_secs(60));
            let worker = run_one(&fixture.client, bridge.as_ref(), &client, &settings, &stop);
            let reviewer = async {
                let permission = tokio::time::timeout(WAIT / 2, pending_permission(&fixture, &id))
                    .await
                    .expect("the worker should publish the permission before the review deadline");
                assert_eq!(permission.tool_call, "call-1");
                assert_eq!(
                    permission.operation,
                    "Action: Edit\nUpdate the rollback guide\n/workspace/guide.md:7"
                );
                let deadline = tokio::time::Instant::now() + WAIT / 3;
                loop {
                    let state = thread(&fixture, &id).await;
                    let task = state.task.as_option().unwrap();
                    let run = task.live_run.as_option();
                    if tokio::time::Instant::now() >= deadline
                        || run.is_some_and(|run| {
                            !run.terminal.is_empty() && !run.diff.is_empty() && !run.result.is_empty()
                        })
                    {
                        let run = run.expect("a pending turn should publish live-run metadata");
                        assert_eq!(run.terminal, "term-7");
                        assert_eq!(run.diff, "/workspace/guide.md");
                        assert_eq!(run.result, "https://example.org/report");
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                let options: Vec<_> = permission
                    .options
                    .iter()
                    .map(|o| (o.option_id.as_str(), o.label.as_str(), o.kind.as_str()))
                    .collect();
                assert_eq!(
                    options,
                    [
                        ("yes", "Allow once", "allow_once"),
                        ("no", "Reject once", "reject_once")
                    ]
                );
                fixture
                    .client
                    .change_task(approve(&fixture, &id, &permission))
                    .await
                    .unwrap();
            };
            let turn = tokio::time::timeout(WAIT, async {
                tokio::pin!(worker);
                tokio::select! {
                    result = &mut worker => panic!("turn ended before review: {result:?}"),
                    () = reviewer => worker.await,
                }
            })
            .await
            .expect("the supervised turn should finish after approval");
            assert_eq!(turn.unwrap(), Turn::Completed { task: id.clone() });
            let state = thread(&fixture, &id).await;
            let task = state.task.as_option().unwrap();
            assert!(task.permission.as_option().is_none());
            assert!(task.live_run.as_option().is_none());
        })
    })
    .await;
    let outcome = seen.permission.lock().unwrap().take().unwrap();
    assert!(matches!(outcome, RequestPermissionOutcome::Selected(ref s) if s.option_id.to_string() == "yes"));
}

#[tokio::test]
async fn a_supervised_permission_timeout_clears_the_request_and_rejects_late_approval() {
    abandon_permission(PermissionError::TimedOut).await;
}

#[tokio::test]
async fn a_supervised_permission_cancellation_clears_the_request_and_rejects_late_approval() {
    abandon_permission(PermissionError::Cancelled).await;
}

async fn abandon_permission(expected: PermissionError) {
    let fixture = board().await;
    let id = ready_task(&fixture, "wait for a supervised permission").await;
    let task = tasks::claim_task(
        &fixture.client,
        &fixture.board,
        RunTarget::Task(id.clone()),
        60_000,
        "permission-claim",
    )
    .await
    .unwrap()
    .unwrap()
    .0;
    tasks::record_session(&fixture.client, &fixture.board, &task, "session-1")
        .await
        .unwrap();

    let timeout = Duration::from_secs(2);
    let responder = BoardPermissionResponder::new(fixture.client.clone(), fixture.board.clone(), timeout);
    responder.bind_task(&task.id, &task.thread_id);
    let request = responder.request(
        PermissionIdentity {
            epoch: task.epoch(),
            session: "session-1".into(),
            tool_call: "call-1".into(),
        },
        vec![PermissionOption::new(
            "yes",
            "Allow once",
            PermissionOptionKind::AllowOnce,
        )],
    );
    let observe = async {
        let permission = pending_permission(&fixture, &id).await;
        if expected == PermissionError::Cancelled {
            responder.cancel();
        }
        permission
    };
    let start = tokio::time::Instant::now();
    let (outcome, permission) = tokio::time::timeout(WAIT, async { tokio::join!(request, observe) })
        .await
        .expect("the permission should be recorded and settle");
    if expected == PermissionError::TimedOut {
        assert!(start.elapsed() >= timeout);
    }
    assert_eq!(outcome, Err(expected));
    let state = thread(&fixture, &id).await;
    let current = state.task.as_option().unwrap();
    assert!(current.permission.as_option().is_none());
    assert_eq!(current.lease.as_option().unwrap().epoch, task.epoch());
    let late = fixture
        .client
        .change_task(approve(&fixture, &id, &permission))
        .await
        .unwrap_err();
    assert_eq!(late.code, connectrpc::ErrorCode::FailedPrecondition);
}

/// Issue #2509. The harness gives each MCP tool call the idempotency key
/// digest(session id, call id), so a tool server can dedupe a rerun of the
/// same action. A worker that dies mid-turn leaves the action's outcome
/// unknown; the replacement that takes the task over must reach the agent
/// under the same session, or even a call the model repeats word for word
/// gets a new key and the external effect happens twice.
#[tokio::test]
async fn a_replacement_worker_reaches_the_agent_under_the_lost_workers_session() {
    let fixture = board().await;
    let id = ready_task(&fixture, "hang mid tool call").await;
    let seen = Arc::new(Seen::default());
    let watched = seen.clone();
    with_agent(seen.clone(), PermissionPolicy::Deny, |bridge, client| Box::pin(async move {
        let stop = CancellationToken::new();
        let settings = settings(&fixture, Duration::from_secs(60));
        let prompted = async |count: usize| {
            while watched.prompts.lock().unwrap().len() < count {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        // The first worker is killed while its agent is mid tool call.
        tokio::select! {
            result = Box::pin(run_one(&fixture.client, bridge.as_ref(), &client, &settings, &stop)) => panic!("the hanging turn ended: {result:?}"),
            () = prompted(1) => {}
        }
        let state = thread(&fixture, &id).await;
        let lease = state.task.as_option().unwrap().lease.as_option().unwrap().clone();
        Box::pin(expire_claim(&fixture, &id, &lease)).await;
        tokio::select! {
            result = Box::pin(run_one(&fixture.client, bridge.as_ref(), &client, &settings, &stop)) => panic!("the hanging turn ended: {result:?}"),
            result = tokio::time::timeout(WAIT, prompted(2)) => result.expect("the replacement prompts the agent"),
        }
    }))
    .await;
    let sessions = seen.sessions.lock().unwrap();
    assert_eq!(sessions.len(), 2, "{sessions:?}");
    assert_eq!(
        sessions[0], sessions[1],
        "the replacement's tool calls would get new idempotency keys"
    );
    let operations = seen.operations.lock().unwrap();
    assert!(operations[0].starts_with("board-task-"), "{operations:?}");
    assert_eq!(
        operations[0], operations[1],
        "the agent continues the cut-off turn only under the same operation id"
    );
}

#[tokio::test]
async fn a_prompt_refused_while_another_turn_runs_is_sent_again() {
    let fixture = board().await;
    let id = ready_task(&fixture, "busy: check the upgrade guide.").await;
    let seen = Arc::new(Seen::default());
    with_agent(seen.clone(), PermissionPolicy::Deny, |bridge, client| async move {
        let stop = CancellationToken::new();
        let settings = settings(&fixture, Duration::from_secs(10));
        let turn = run_one(&fixture.client, bridge.as_ref(), &client, &settings, &stop)
            .await
            .unwrap();
        assert_eq!(turn, Turn::Completed { task: id.clone() });
    })
    .await;
    let operations = seen.operations.lock().unwrap();
    assert_eq!(operations.len(), 2, "{operations:?}");
    assert_eq!(operations[0], operations[1], "the retry names the same operation");
}

#[tokio::test]
async fn a_worker_that_loses_its_claim_leaves_the_turn_for_the_next_claim() {
    let fixture = board().await;
    let id = ready_task(&fixture, "hang until taken over").await;
    let seen = Arc::new(Seen::default());
    let watched = seen.clone();
    with_agent(seen.clone(), PermissionPolicy::Deny, |bridge, client| async move {
        let seen = watched;
        let stop = CancellationToken::new();
        let settings = settings(&fixture, Duration::from_secs(3));
        let worker = run_one(&fixture.client, bridge.as_ref(), &client, &settings, &stop);
        let expire = async {
            while seen.prompts.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            // The worker may renew between the read and the expiry; read
            // the renewed lease and expire that one instead.
            loop {
                let state = thread(&fixture, &id).await;
                let lease = state.task.as_option().unwrap().lease.as_option().unwrap().clone();
                if Box::pin(try_expire_claim(&fixture, &id, &lease)).await.is_ok() {
                    break;
                }
            }
        };
        let (result, ()) = tokio::time::timeout(WAIT, async { tokio::join!(worker, expire) })
            .await
            .expect("the worker notices the lost claim within a renewal");
        assert!(result.is_err());
        assert_eq!(thread(&fixture, &id).await.task.as_option().unwrap().state, "ready");
        // The next claim's prompt goes down the session's command stream
        // after any cancel the lost claim sent, so once it arrives a cancel
        // would have too.
        tokio::select! {
            result = Box::pin(run_one(&fixture.client, bridge.as_ref(), &client, &settings, &stop)) => panic!("the hanging turn ended: {result:?}"),
            () = async {
                while seen.prompts.lock().unwrap().len() < 2 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            } => {}
            () = tokio::time::sleep(WAIT) => panic!("the next claim never prompted the agent"),
        }
        assert!(
            seen.cancelled.lock().unwrap().is_empty(),
            "a cancel from the lost claim would stop the turn the next claim resumes"
        );
    })
    .await;
}
