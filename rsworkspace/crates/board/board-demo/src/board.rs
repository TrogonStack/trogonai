//! The Board gateway, served in-process for one run.
//!
//! It is the same `Gateway` and JetStream `Store` that `board-server` runs. In
//! place of OIDC and SpiceDB it accepts one bearer token minted for the run,
//! which grants the operator role to whoever holds it: the demo and its worker.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result};
use board_client::BoardClient;
use board_client::trogonai::board::v1alpha1 as api;
use board_domain::board::{AccessContext, Permission, Principal};
use board_runtime::Store;
use board_runtime::access::Caller;
use board_server::Gateway;
use board_server::auth::{Authority, valid_profile};
use connectrpc::{ConnectError, ErrorCode};
use serde::Serialize;

use crate::constants::CHANNEL;

/// Accepts exactly one bearer token, as the operator.
struct RunToken(String);

#[async_trait::async_trait]
impl Authority for RunToken {
    async fn assignment_ids(&self) -> Result<BTreeSet<String>, ConnectError> {
        Ok(BTreeSet::new())
    }
    async fn assignment_identity(&self, _: &Store, _: &str, _: &str) -> Result<Option<Caller>, ConnectError> {
        Ok(None)
    }
    async fn caller(&self, _: &Store, _: &str, bearer: &str, profile: Option<&str>) -> Result<Caller, ConnectError> {
        if self.0 != bearer {
            return Err(ConnectError::new(ErrorCode::Unauthenticated, "unrecognized credential"));
        }
        if profile.is_some_and(|profile| !valid_profile(profile)) {
            return Err(ConnectError::new(ErrorCode::InvalidArgument, "invalid profile"));
        }
        let operator = "operator"
            .to_owned()
            .try_into()
            .map_err(|_| ConnectError::new(ErrorCode::Internal, "invalid principal"))?;
        Ok(Caller {
            profile_details: None,
            credential_until: None,
            can_create_board: true,
            profile: profile.map(str::to_owned),
            access: AccessContext {
                github: None,
                principal: Principal::Person(operator),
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

/// One step of a Board plan.
#[derive(Serialize)]
struct PlanStep<'a> {
    text: &'a str,
}

/// A running gateway and a client for it.
pub struct LocalBoard {
    pub endpoint: String,
    pub token: String,
    pub client: BoardClient,
}

/// Serve the gateway on a loopback port over the given NATS connection.
pub async fn serve(nats: async_nats::Client, token: String) -> Result<LocalBoard> {
    serve_on(nats, token, SocketAddr::from(([127, 0, 0, 1], 0))).await
}

/// Serve the gateway on `listen` over the given NATS connection.
///
/// The caller decides where to listen: `serve` binds an ephemeral loopback
/// port, and `board-dev` a fixed one after [`crate::dev`] has checked it.
pub async fn serve_on(nats: async_nats::Client, token: String, listen: SocketAddr) -> Result<LocalBoard> {
    let store = Store::open(async_nats::jetstream::new(nats))
        .await
        .context("open the Board store on JetStream")?;
    let gateway = Gateway {
        store,
        auth: Arc::new(RunToken(token.clone())),
    };
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("bind the Board gateway on {listen}"))?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let router = gateway.router();
    tokio::spawn(async move { axum::serve(listener, router).await });
    let client = board_client::connect(&endpoint, connectrpc::Protocol::Connect, Some(&token), None)?;
    Ok(LocalBoard {
        endpoint,
        token,
        client,
    })
}

impl LocalBoard {
    /// Create a board named `name` with the id `id`.
    pub async fn create_board(&self, id: &str, name: &str) -> Result<()> {
        self.client
            .mutate_board(api::MutateBoardRequest {
                board_id: id.to_owned(),
                action: Some(api::mutate_board_request::Action::CreateName(name.to_owned())),
                ..Default::default()
            })
            .await
            .context("create the demo board")?;
        Ok(())
    }

    /// Queue one ready task on [`CHANNEL`]. Returns its task ID.
    pub async fn queue_task(&self, board: &str, text: &str) -> Result<String> {
        let plan = serde_json::to_vec(&[PlanStep { text }])?;
        board_client::tasks::create_plan(&self.client, board, CHANNEL, "demo", &plan)
            .await?
            .into_iter()
            .next()
            .context("the plan created no task")
    }

    /// The task's thread as it stands.
    pub async fn thread(&self, board: &str, id: &str) -> Result<api::Thread> {
        Ok(self
            .client
            .get_thread(api::GetThreadRequest {
                board_id: board.to_owned(),
                thread_id: board_domain::board::task_thread_id(id).context("invalid task ID")?,
                ..Default::default()
            })
            .await?
            .into_owned())
    }
}
