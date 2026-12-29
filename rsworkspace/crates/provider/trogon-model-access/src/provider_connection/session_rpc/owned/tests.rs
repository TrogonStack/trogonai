use std::sync::{Arc, Mutex};

use grpc_nats_micro::{ContentType, ServiceFault};
use nkeys::KeyPair;
use trogon_decider_runtime::StreamPosition;
use trogon_identity_types::SubjectPrincipal;
use trogon_secrets_client::TenantAccount;
use uuid::Uuid;

use super::super::super::settings_rpc::{Caller, unavailable};
use super::super::{BrokerTurns, Dispatch, Operation, Request, Response, denied, matches};
use super::*;

struct RecordingTurns {
    project: String,
    connection: String,
    calls: Mutex<Vec<Request>>,
    live: Mutex<bool>,
}

impl settings_rpc::Operation for Arc<RecordingTurns> {
    const SERVICE: &'static str = "ProviderSessionService";
    const METHOD: &'static str = "RunSessionTurn";
    const DESCRIPTION: &'static str = "Recording operation";

    async fn call(&self, _caller: &Caller, bytes: &[u8], encoding: ContentType) -> Result<Vec<u8>, ServiceFault> {
        if !*self.live.lock().unwrap() {
            return Err(denied());
        }
        let request: Request = encoding
            .decode(bytes)
            .map_err(|_| ServiceFault::invalid_argument("invalid Session turn"))?;
        assert_eq!(request.parent_node_id, self.project);
        assert_eq!(request.connection_id, self.connection);
        self.calls.lock().unwrap().push(request.clone());
        let response = Response {
            parent_node_id: request.parent_node_id.clone(),
            connection_id: request.connection_id.clone(),
            expected_revision: request.expected_revision,
            turn_id: request.turn_id.clone(),
            model: "openai/gpt-4.1-2025-04-14".into(),
            text: "sealed".into(),
        };
        assert!(matches(&request, &response));
        encoding.encode(&response).map_err(|_| unavailable())
    }
}

fn caller() -> Caller {
    Caller {
        tenant: TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap(),
        person: SubjectPrincipal::from_tokens("person", "owner").unwrap(),
    }
}

fn bound(turns: Arc<RecordingTurns>) -> OwnedSessionTurn {
    let project = turns.project.clone();
    let connection = turns.connection.clone();
    OwnedSessionTurn::bind(turns, project, connection, caller())
}

#[tokio::test]
async fn owned_turn_binds_project_and_connection_from_the_installed_slot() {
    let turns = Arc::new(RecordingTurns {
        project: "project".into(),
        connection: "primary".into(),
        calls: Mutex::new(Vec::new()),
        live: Mutex::new(true),
    });
    let turn = bound(turns.clone());
    let _retire = turn.retire_on_drop();
    let id = Uuid::new_v4();
    let revision = StreamPosition::try_new(3).unwrap();
    let reply = turn.run(revision, id, "prompt").await.unwrap();
    assert_eq!(
        reply,
        OwnedSessionReply {
            model: "openai/gpt-4.1-2025-04-14".into(),
            text: "sealed".into(),
        }
    );
    let calls = turns.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].parent_node_id, "project");
    assert_eq!(calls[0].connection_id, "primary");
    assert_eq!(calls[0].expected_revision, 3);
    assert_eq!(calls[0].turn_id, id.to_string());
    assert_eq!(calls[0].prompt, "prompt");
}

#[tokio::test]
async fn withdrawing_the_owner_refuses_escaped_guest_calls() {
    let turns = Arc::new(RecordingTurns {
        project: "project".into(),
        connection: "primary".into(),
        calls: Mutex::new(Vec::new()),
        live: Mutex::new(true),
    });
    let turn = bound(turns.clone());
    let retire = turn.retire_on_drop();
    let id = Uuid::new_v4();
    let revision = StreamPosition::try_new(1).unwrap();
    drop(retire);
    let denied = turn.run(revision, id, "later").await.unwrap_err();
    assert_eq!(denied.status().code, 7);
    assert!(turns.calls.lock().unwrap().is_empty());

    *turns.live.lock().unwrap() = false;
    let turn = bound(turns.clone());
    let _retire = turn.retire_on_drop();
    let denied = turn
        .run(StreamPosition::try_new(2).unwrap(), Uuid::new_v4(), "gone")
        .await
        .unwrap_err();
    assert_eq!(denied.status().code, 7);
}

#[tokio::test]
async fn retiring_the_owner_drops_an_in_flight_guest_call() {
    let turn = OwnedSessionTurn::bind(Pending, "project".into(), "primary".into(), caller());
    let retire = turn.retire_on_drop();
    let call = turn.run(StreamPosition::try_new(1).unwrap(), Uuid::new_v4(), "prompt");
    tokio::pin!(call);
    assert!(futures_util::poll!(&mut call).is_pending());
    drop(retire);
    let fault = tokio::time::timeout(std::time::Duration::from_secs(1), call)
        .await
        .expect("pending guest call was not cancelled")
        .unwrap_err();
    assert_eq!(fault.status().code, 7);
}

struct Pending;

impl settings_rpc::Operation for Pending {
    const SERVICE: &'static str = "ProviderSessionService";
    const METHOD: &'static str = "RunSessionTurn";
    const DESCRIPTION: &'static str = "Pending operation";
    const TIMEOUT: std::time::Duration = std::time::Duration::from_millis(50);

    async fn call(&self, _: &Caller, _: &[u8], _: ContentType) -> Result<Vec<u8>, ServiceFault> {
        std::future::pending().await
    }
}

#[tokio::test]
async fn owned_turn_honors_the_installed_operation_timeout() {
    let turn = OwnedSessionTurn::bind(Pending, "project".into(), "primary".into(), caller());
    let _retire = turn.retire_on_drop();
    let call = turn.run(StreamPosition::try_new(1).unwrap(), Uuid::new_v4(), "prompt");
    let fault = tokio::time::timeout(std::time::Duration::from_secs(2), call)
        .await
        .expect("operation timeout was skipped")
        .unwrap_err();
    assert_eq!(fault.status().code, 14);
}

#[tokio::test]
async fn reserved_session_rejects_direct_rpc_before_the_owned_turn() {
    let turns = Arc::new(RecordingTurns {
        project: "project".into(),
        connection: "primary".into(),
        calls: Mutex::new(Vec::new()),
        live: Mutex::new(true),
    });
    let encoding = ContentType::Protobuf;
    let request = Request {
        parent_node_id: turns.project.clone(),
        connection_id: turns.connection.clone(),
        expected_revision: 1,
        turn_id: Uuid::new_v4().to_string(),
        prompt: "direct".into(),
    };
    let bytes = encoding.encode(&request).unwrap();
    let mut broker = BrokerTurns {
        dispatch: Dispatch::Reserved,
        turns: turns.clone(),
    };
    let refused = broker.call(&caller(), &bytes, encoding).await;
    assert!(matches!(refused, Err(err) if err.status().code == 8));
    assert!(turns.calls.lock().unwrap().is_empty());
    let turn = bound(turns.clone());
    let _guard = turn.retire_on_drop();
    turn.run(StreamPosition::try_new(1).unwrap(), Uuid::new_v4(), "approved")
        .await
        .unwrap();
    assert_eq!(turns.calls.lock().unwrap()[0].prompt, "approved");
    broker.dispatch = Dispatch::Shared;
    broker.call(&caller(), &bytes, encoding).await.unwrap();
    assert_eq!(turns.calls.lock().unwrap()[1].prompt, "direct");
}
