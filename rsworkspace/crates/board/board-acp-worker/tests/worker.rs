//! The worker against a real Board gateway and an agent served over ACP on
//! NATS: claim, prompt, permission, answer, and what happens to the task.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_nats::jetstream::provision::provision_selected_streams;
use acp_nats::nats::AcpStream;
use acp_nats::{AcpPrefix, AcpSessionId, AgentHandler, Bridge, ClientHandler, Config, NatsClientProxy, NatsConfig};
use acp_nats_agent::AgentSideNatsConnection;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    AuthenticateRequest, AuthenticateResponse, CancelNotification, ContentBlock, ContentChunk, InitializeRequest,
    InitializeResponse, LoadSessionRequest, LoadSessionResponse, NewSessionRequest, NewSessionResponse,
    PermissionOption, PermissionOptionKind, PromptRequest, PromptResponse, RequestPermissionOutcome,
    RequestPermissionRequest, SessionNotification, SessionUpdate, StopReason, TextContent, ToolCallUpdate,
    ToolCallUpdateFields,
};
use board_acp_worker::{PermissionPolicy, TaskClient, Turn, WorkerSettings, run_one};
use board_client::tasks::{self, RunTarget, create_plan};
use board_client::trogonai::board::v1 as api;
use board_domain::board::{AccessContext, Permission, Principal};
use board_domain::task::TaskCommand;
use board_domain::thread::{ThreadAction, ThreadCommand};
use board_runtime::test_support as board_nats;
use board_runtime::{Store, access::Caller};
use board_server::{Gateway, auth::Authority};
use connectrpc::{ConnectError, ErrorCode};
use tokio_util::sync::CancellationToken;
use trogon_nats::jetstream::NatsJetStreamClient;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::time::SystemClock;
use ulid::Ulid;

const WAIT: Duration = Duration::from_secs(10);

struct Operator(String);

#[async_trait::async_trait]
impl Authority for Operator {
    async fn assignment_ids(&self) -> Result<BTreeSet<String>, ConnectError> {
        Ok(BTreeSet::new())
    }
    async fn assignment_identity(&self, _: &Store, _: &str, _: &str) -> Result<Option<Caller>, ConnectError> {
        Ok(None)
    }
    async fn caller(&self, _: &Store, _: &str, bearer: &str, _: Option<&str>) -> Result<Caller, ConnectError> {
        if self.0 != bearer {
            return Err(ConnectError::new(ErrorCode::Unauthenticated, "unrecognized credential"));
        }
        Ok(Caller {
            profile_details: None,
            credential_until: None,
            can_create_board: true,
            profile: None,
            access: AccessContext {
                github: None,
                principal: Principal::Person("operator".to_owned().try_into().unwrap()),
                groups: BTreeSet::new(),
                role_cap: BTreeSet::from([
                    Permission::Read,
                    Permission::React,
                    Permission::Post,
                    Permission::Label,
                    Permission::Manage,
                ]),
                delegated_cap: None,
            },
        })
    }
}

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
        let ask = RequestPermissionRequest::new(
            args.session_id.clone(),
            ToolCallUpdate::new("call-1", ToolCallUpdateFields::new()),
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
    async fn cancel(&self, args: CancelNotification) -> agent_client_protocol::Result<()> {
        self.seen.cancelled.lock().unwrap().push(args.session_id.0.to_string());
        Ok(())
    }
}

struct BoardFixture {
    client: board_client::BoardClient,
    board: String,
    nats: board_nats::Server,
    _server: tokio::task::JoinHandle<std::io::Result<()>>,
}

async fn board() -> BoardFixture {
    Box::pin(board_with_router(std::convert::identity)).await
}

async fn board_with_router(wrap: impl FnOnce(axum::Router) -> axum::Router) -> BoardFixture {
    let nats = board_nats::Server::start().await;
    let owner = Ulid::generate().to_string();
    let gateway = Gateway {
        store: Store::open(nats.jetstream().await).await.unwrap(),
        auth: Arc::new(Operator(owner.clone())),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let router = wrap(gateway.router());
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let client = board_client::connect(&endpoint, connectrpc::Protocol::Connect, Some(&owner), None).unwrap();
    let board = format!("brd-{}", Ulid::generate().to_string().to_lowercase());
    client
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Agents".into())),
            ..Default::default()
        })
        .await
        .unwrap();
    BoardFixture {
        client,
        board,
        nats,
        _server: server,
    }
}

async fn thread(fixture: &BoardFixture, id: &str) -> api::Thread {
    fixture
        .client
        .get_thread(api::GetThreadRequest {
            board_id: fixture.board.clone(),
            thread_id: id.into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
}

fn settings(fixture: &BoardFixture, lease: Duration) -> WorkerSettings {
    WorkerSettings {
        board: fixture.board.clone(),
        channel: "agents".into(),
        labels: Default::default(),
        lease,
        wait: Duration::from_millis(500),
        cwd: std::env::temp_dir(),
    }
}

/// Serve the fake agent on a fresh NATS server and run `body` with a bridge
/// to it and the worker's client half.
async fn with_agent<F, Fut>(seen: Arc<Seen>, policy: PermissionPolicy, body: F)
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
            let client = Arc::new(TaskClient::new(policy));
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

/// Queue one task on the worker's channel and return its thread id.
async fn ready_task(fixture: &BoardFixture, text: &str) -> String {
    let plan = serde_json::to_vec(&serde_json::json!([{ "text": text }])).unwrap();
    create_plan(&fixture.client, &fixture.board, "agents", "plan", &plan)
        .await
        .unwrap()
        .remove(0)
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

/// Advance the reactor to the end of the lost worker's lease without sleeping.
async fn expire_claim(fixture: &BoardFixture, id: &str, lease: &api::Lease) {
    try_expire_claim(fixture, id, lease).await.unwrap();
}

/// [`expire_claim`], failing when the lease was renewed after it was read.
async fn try_expire_claim(fixture: &BoardFixture, id: &str, lease: &api::Lease) -> anyhow::Result<()> {
    let store = Store::open(fixture.nats.jetstream().await).await?;
    Box::pin(store.thread(
        &fixture.board,
        &ThreadCommand {
            actor: "board.reactor".into(),
            actor_profile: None,
            actor_is_workload: false,
            can_write_locked: true,
            thread_id: id.into(),
            idempotency_key: None,
            action: ThreadAction::Task {
                command: TaskCommand::Expire { epoch: lease.epoch },
                now_ms: lease.expires_at_ms,
            },
        },
    ))
    .await?;
    Ok(())
}

#[tokio::test]
async fn worker_loss_after_first_result_write_leaves_one_answer_after_expiry() {
    // Hold the first successful result response at the gateway. Dropping run_one
    // here kills the worker before it can send any follow-up command. The
    // worker's first write is the agent session it records, which passes.
    let (signal, committed) = tokio::sync::oneshot::channel();
    let signal = Arc::new(Mutex::new(Some(signal)));
    let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let fixture = Box::pin(board_with_router(|router| {
        router.layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let (signal, writes) = (signal.clone(), writes.clone());
                async move {
                    let path = request.uri().path();
                    let write = path.ends_with("/WriteMessage") || path.ends_with("/ChangeTask");
                    let response = next.run(request).await;
                    let result = write
                        && response.status().is_success()
                        && writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0;
                    if result {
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
    // Hold the worker's second write, its answer, before it reaches Board.
    // The first is the agent session it records, which passes.
    let (signal, held) = tokio::sync::oneshot::channel();
    let signal = Arc::new(Mutex::new(Some(signal)));
    let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let fixture = Box::pin(board_with_router(|router| {
        router.layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let (signal, writes) = (signal.clone(), writes.clone());
                async move {
                    let path = request.uri().path();
                    let write = path.ends_with("/WriteMessage") || path.ends_with("/ChangeTask");
                    if write && writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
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
            RunTarget::Thread(id.clone()),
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
        assert_eq!(thread(&fixture, &id).await.task.as_option().unwrap().state, "failed");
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
            let request: api::ChangeTaskRequest =
                serde_json::from_value(serde_json::json!({"boardId": fixture.board, "threadId": id, "cancel": {}}))
                    .unwrap();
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
