//! A Board gateway served in-process for the worker's integration tests, and
//! the Board calls the tests make on it.

#![allow(dead_code, reason = "each test binary uses its own part of the fixtures")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use board_acp_worker::WorkerSettings;
use board_client::tasks::create_plan;
use board_client::trogonai::board::v1alpha1 as api;
use board_domain::board::{AccessContext, Permission, Principal};
use board_domain::task::TaskCommand;
use board_domain::thread::{ThreadAction, ThreadCommand};
use board_runtime::test_support as board_nats;
use board_runtime::{Store, access::Caller};
use board_server::{Gateway, auth::Authority};
use connectrpc::{ConnectError, ErrorCode};
use ulid::Ulid;

pub struct Operator(pub String);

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

pub struct BoardFixture {
    pub client: board_client::BoardClient,
    pub board: String,
    pub nats: board_nats::Server,
    _server: tokio::task::JoinHandle<std::io::Result<()>>,
}

pub async fn board() -> BoardFixture {
    Box::pin(board_with_router(std::convert::identity)).await
}

pub async fn board_with_router(wrap: impl FnOnce(axum::Router) -> axum::Router) -> BoardFixture {
    let nats = board_nats::Server::start().await;
    let owner = Ulid::generate().to_string();
    let gateway = Gateway {
        store: Store::open(nats.jetstream().await)
            .await
            .unwrap()
            .with_supervision_writes(true)
            .with_live_run_details(true),
        auth: Arc::new(Operator(owner.clone())),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let router = wrap(gateway.router());
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let client = board_client::connect(&endpoint, connectrpc::Protocol::Connect, Some(&owner), None).unwrap();
    let board = board_client::new_board_id();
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

pub async fn thread(fixture: &BoardFixture, id: &str) -> api::Thread {
    fixture
        .client
        .get_thread(api::GetThreadRequest {
            board_id: fixture.board.clone(),
            thread_id: board_domain::board::task_thread_id(id).unwrap(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
}

pub fn settings(fixture: &BoardFixture, lease: Duration) -> WorkerSettings {
    WorkerSettings {
        board: fixture.board.clone(),
        channel: "agents".into(),
        labels: Default::default(),
        lease,
        wait: Duration::from_millis(500),
        cwd: std::env::temp_dir(),
    }
}

/// Queue one task on the worker's channel and return its task ID.
pub async fn ready_task(fixture: &BoardFixture, text: &str) -> String {
    let plan = serde_json::to_vec(&serde_json::json!([{ "text": text }])).unwrap();
    create_plan(&fixture.client, &fixture.board, "agents", "plan", &plan)
        .await
        .unwrap()
        .remove(0)
}

/// Advance the reactor to the end of the lost worker's lease without sleeping.
pub async fn expire_claim(fixture: &BoardFixture, id: &str, lease: &api::Lease) {
    try_expire_claim(fixture, id, lease).await.unwrap();
}

/// [`expire_claim`], failing when the lease was renewed after it was read.
pub async fn try_expire_claim(fixture: &BoardFixture, id: &str, lease: &api::Lease) -> anyhow::Result<()> {
    let store = Store::open(fixture.nats.jetstream().await).await?;
    Box::pin(store.thread(
        &fixture.board,
        &ThreadCommand {
            actor: "board.reactor".into(),
            actor_profile: None,
            actor_is_workload: false,
            can_write_locked: true,
            thread_id: board_domain::board::task_thread_id(id).unwrap(),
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
