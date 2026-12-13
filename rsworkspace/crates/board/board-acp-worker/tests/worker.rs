//! The worker against a real Board gateway and an agent served over ACP on
//! NATS: claim, prompt, permission, answer, and what happens to the task.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_nats::jetstream::provision::provision_selected_streams;
use acp_nats::nats::AcpStream;
use acp_nats::{AcpPrefix, AcpSessionId, AgentHandler, Bridge, ClientHandler, Config, NatsClientProxy, NatsConfig};
use acp_nats_agent::AgentSideNatsConnection;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    AuthenticateRequest, AuthenticateResponse, CancelNotification, ContentBlock, ContentChunk, InitializeRequest,
    InitializeResponse, NewSessionRequest, NewSessionResponse, PermissionOption, PermissionOptionKind, PromptRequest,
    PromptResponse, RequestPermissionOutcome, RequestPermissionRequest, SessionNotification, SessionUpdate, StopReason,
    TextContent, ToolCallUpdate, ToolCallUpdateFields,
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
    permission: Mutex<Option<RequestPermissionOutcome>>,
    cancelled: Mutex<Vec<String>>,
}

/// An agent that asks one permission and answers from the prompt: a task
/// saying "silent" gets no text, one saying "hang" never ends its turn.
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
        Ok(NewSessionResponse::new(format!(
            "s{}",
            Ulid::generate().to_string().to_lowercase()
        )))
    }
    async fn prompt(&self, args: PromptRequest) -> agent_client_protocol::Result<PromptResponse> {
        let ContentBlock::Text(text) = &args.prompt[0] else {
            panic!("the worker sends text")
        };
        self.seen.prompts.lock().unwrap().push(text.text.clone());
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
        if !text.text.contains("silent") {
            let chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(
                "The guide has a Rollback heading.",
            )));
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
    let store = Store::open(fixture.nats.jetstream().await).await.unwrap();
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
    .await
    .unwrap();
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
                    let path = request.uri().path();
                    let result = path.ends_with("/WriteMessage") || path.ends_with("/ChangeTask");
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
