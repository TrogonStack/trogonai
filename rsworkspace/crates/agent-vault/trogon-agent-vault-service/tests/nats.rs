//! The service over a real NATS JetStream server: provisioning, an Execute
//! and a Query round trip through the protobuf codec, a refusal, and the
//! guarantee that no reply carries a submitted secret.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::time::Duration;

use buffa::Message as _;
use bytes::Bytes;
use support::PROJECT;
use tokio_util::sync::CancellationToken;
use trogon_agent_vault_service::memory::InMemoryPorts;
use trogon_agent_vault_service::service::AgentVaultService;
use trogon_agent_vault_service::subjects::AgentVaultSubjects;
use trogon_agent_vault_service::{host, serve, topology};
use trogon_decider_nats::JetStreamStore;
use trogon_decider_nats_server::find_detail;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_proto::agent_vault::service_v1alpha1 as proto;
use trogonai_proto::agent_vault::{AgentVaultQueryCase, AgentVaultRequestCase};
use trogonai_proto::google::rpc::{Code, ErrorInfo, Status};

const PASSWORD: &str = "nats-pw-canary-3c19e0aa";
const EXECUTE: &str = "agent_vault.person.alice.AgentVaultService.Execute";
const QUERY: &str = "agent_vault.person.alice.AgentVaultService.Query";
const WAIT: Duration = Duration::from_secs(20);

struct Running {
    _server: JetStreamTestServer,
    nats: async_nats::Client,
    stop: CancellationToken,
    done: tokio::task::JoinHandle<()>,
}

impl Running {
    async fn start() -> Self {
        let server = JetStreamTestServer::start_with_atomic_batches().await;
        let nats = server.client().await;
        let js = async_nats::jetstream::new(nats.clone());
        let provisioned = topology::open(&js).await.unwrap();
        let store = JetStreamStore::builder(js, provisioned.events, provisioned.snapshots)
            .with_subject_resolver(AgentVaultSubjects::new().unwrap());
        let service = AgentVaultService::new(store, InMemoryPorts::new().ports());
        let bound = serve::AgentVaultServer::bind(nats.clone(), host::endpoints(&service).unwrap())
            .await
            .unwrap();
        let stop = CancellationToken::new();
        let shutdown = stop.clone();
        let done = tokio::spawn(async move { bound.run(shutdown.cancelled_owned()).await });
        Self {
            _server: server,
            nats,
            stop,
            done,
        }
    }

    async fn call(&self, subject: &str, payload: Vec<u8>) -> Vec<u8> {
        tokio::time::timeout(WAIT, self.nats.request(subject.to_owned(), Bytes::from(payload)))
            .await
            .expect("the service answered in time")
            .unwrap()
            .payload
            .to_vec()
    }

    async fn execute(&self, command: AgentVaultRequestCase) -> Vec<u8> {
        let request = proto::AgentVaultRequest {
            command: Some(command),
            ..Default::default()
        };
        self.call(EXECUTE, request.encode_to_vec()).await
    }

    async fn query(&self, query: AgentVaultQueryCase) -> Vec<u8> {
        let request = proto::AgentVaultQuery {
            query: Some(query),
            ..Default::default()
        };
        self.call(QUERY, request.encode_to_vec()).await
    }

    async fn stop(self) {
        self.stop.cancel();
        self.done.await.unwrap();
    }
}

fn accepted(bytes: &[u8]) -> proto::AgentVaultAccepted {
    proto::AgentVaultAccepted::decode_from_slice(bytes).expect("an accepted reply")
}

#[tokio::test]
async fn provisioning_creates_the_event_stream_and_is_repeatable() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = async_nats::jetstream::new(server.client().await);
    topology::open(&js).await.unwrap();
    topology::open(&js).await.unwrap();
    let mut stream = js.get_stream("AGENT_VAULT_EVENTS").await.unwrap();
    let info = stream.info().await.unwrap();
    assert!(info.config.allow_atomic_publish);
    assert!(info.config.deny_delete && info.config.deny_purge);
    assert!(!info.config.allow_direct);
}

#[tokio::test]
async fn a_login_is_added_read_back_and_never_echoed() {
    let running = Running::start().await;

    let opened = accepted(
        &running
            .execute(AgentVaultRequestCase::OpenVault(Box::new(proto::OpenVaultRequest {
                project_id: PROJECT.to_owned(),
                ..Default::default()
            })))
            .await,
    );
    let vault = opened.vault_id.expect("a vault id");

    let added_bytes = running
        .execute(AgentVaultRequestCase::AddLogin(Box::new(proto::AddLoginRequest {
            vault_id: vault.clone(),
            username: "alice".to_owned(),
            password: PASSWORD.to_owned(),
            websites: vec!["example.com".to_owned()],
            ..Default::default()
        })))
        .await;
    let item = accepted(&added_bytes).item_id.expect("an item id");

    let item_bytes = running
        .query(AgentVaultQueryCase::GetItem(Box::new(proto::GetItemRequest {
            vault_id: vault.clone(),
            item_id: item.clone(),
            ..Default::default()
        })))
        .await;
    let reply = proto::AgentVaultQueryReply::decode_from_slice(&item_bytes).unwrap();
    let Some(trogonai_proto::agent_vault::AgentVaultQueryReplyCase::Item(view)) = reply.reply else {
        panic!("expected an item reply");
    };
    assert_eq!(view.username.as_deref(), Some("alice"));

    let list_bytes = running
        .query(AgentVaultQueryCase::ListItems(Box::new(proto::ListItemsRequest {
            vault_id: vault,
            ..Default::default()
        })))
        .await;
    for bytes in [&added_bytes, &item_bytes, &list_bytes] {
        assert!(
            !bytes.windows(PASSWORD.len()).any(|w| w == PASSWORD.as_bytes()),
            "a reply carried the submitted password"
        );
    }
    running.stop().await;
}

#[tokio::test]
async fn a_refusal_and_a_stranger_get_typed_statuses() {
    let running = Running::start().await;
    let opened = accepted(
        &running
            .execute(AgentVaultRequestCase::OpenVault(Box::new(proto::OpenVaultRequest {
                project_id: PROJECT.to_owned(),
                ..Default::default()
            })))
            .await,
    );
    let vault = opened.vault_id.unwrap();
    for _ in 0..2 {
        let _ = running
            .execute(AgentVaultRequestCase::AddEnvironmentSecret(Box::new(
                proto::AddEnvironmentSecretRequest {
                    vault_id: vault.clone(),
                    variable_name: "API_TOKEN".to_owned(),
                    value: "v".to_owned(),
                    ..Default::default()
                },
            )))
            .await;
    }
    let second = running
        .execute(AgentVaultRequestCase::AddEnvironmentSecret(Box::new(
            proto::AddEnvironmentSecretRequest {
                vault_id: vault.clone(),
                variable_name: "API_TOKEN".to_owned(),
                value: "v".to_owned(),
                ..Default::default()
            },
        )))
        .await;
    let status = Status::decode_from_slice(&second).expect("a status");
    assert_eq!(status.code, Code::FAILED_PRECONDITION as i32);
    let info = find_detail::<ErrorInfo>(&status).expect("an ErrorInfo");
    assert_eq!(info.reason, "VARIABLE_NAME_TAKEN");

    // Another person is not the owner and cannot read the vault.
    let request = proto::AgentVaultQuery {
        query: Some(AgentVaultQueryCase::VaultSummary(Box::new(
            proto::GetVaultSummaryRequest {
                vault_id: vault,
                ..Default::default()
            },
        ))),
        ..Default::default()
    };
    let denied = running
        .call(
            "agent_vault.person.mallory.AgentVaultService.Query",
            request.encode_to_vec(),
        )
        .await;
    let status = Status::decode_from_slice(&denied).expect("a status");
    assert_eq!(status.code, Code::PERMISSION_DENIED as i32);

    let malformed = running.call(EXECUTE, b"\xff".to_vec()).await;
    let status = Status::decode_from_slice(&malformed).expect("a status");
    assert_eq!(status.code, Code::INVALID_ARGUMENT as i32);
    running.stop().await;
}
