use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::{Network, Transport};
use durable_nats_sdk::wire::{
    ResponseEnvelope, TaskAcquireData, WorkerAnnounceData, WorkerFunction,
    MAX_WORKER_DECLARATION_PAIRS, VERSION,
};
use futures::Stream;
use serde_json::{json, Value};

#[derive(Default)]
struct CountingNetwork {
    sends: AtomicUsize,
}

#[async_trait]
impl Network for CountingNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        self.sends.fetch_add(1, Ordering::SeqCst);
        let request: Value = serde_json::from_str(&request_json)?;
        Ok(json!({
            "kind": request["kind"],
            "head": {
                "corrId": request["head"]["corrId"],
                "status": 200,
                "version": VERSION,
            },
            "data": {},
        })
        .to_string())
    }

    async fn subscribe(
        &self,
        _subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        unreachable!("request validation tests do not subscribe")
    }

    fn new_inbox(&self) -> String {
        "_INBOX.validation".to_owned()
    }
}

fn declaration(count: usize) -> Vec<WorkerFunction> {
    (0..count)
        .map(|_| WorkerFunction {
            function: "work".to_owned(),
            version: None,
        })
        .collect()
}

fn acquire(declaration: Vec<WorkerFunction>) -> TaskAcquireData {
    TaskAcquireData {
        id: "task-1".to_owned(),
        version: 0,
        pid: "worker-1".to_owned(),
        ttl: 5_000,
        declaration,
    }
}

fn announce(group: &str, declaration: Vec<WorkerFunction>) -> WorkerAnnounceData {
    WorkerAnnounceData {
        group: group.to_owned(),
        declaration,
    }
}

fn assert_invalid_request(result: Result<ResponseEnvelope>, operation: &str) {
    match result.expect_err("invalid request must be refused") {
        ClientError::InvalidRequest {
            operation: actual,
            message,
        } => {
            assert_eq!(actual, operation);
            assert!(!message.is_empty());
        }
        other => panic!("expected InvalidRequest, got {other:?}"),
    }
}

#[tokio::test]
async fn task_acquire_send_path_enforces_the_declaration_bound() {
    for count in [
        MAX_WORKER_DECLARATION_PAIRS,
        MAX_WORKER_DECLARATION_PAIRS + 1,
    ] {
        let network = Arc::new(CountingNetwork::default());
        let transport = Transport::new(network.clone(), "validation");
        let result = transport
            .send("task.acquire", acquire(declaration(count)))
            .await;

        if count == MAX_WORKER_DECLARATION_PAIRS {
            assert!(result.is_ok(), "256 pairs must be accepted: {result:?}");
            assert_eq!(network.sends.load(Ordering::SeqCst), 1);
        } else {
            assert_invalid_request(result, "task.acquire");
            assert_eq!(network.sends.load(Ordering::SeqCst), 0);
        }
    }
}

#[tokio::test]
async fn worker_announce_send_path_enforces_the_declaration_bound() {
    for count in [
        MAX_WORKER_DECLARATION_PAIRS,
        MAX_WORKER_DECLARATION_PAIRS + 1,
    ] {
        let network = Arc::new(CountingNetwork::default());
        let transport = Transport::new(network.clone(), "validation");
        let result = transport
            .send("worker.announce", announce("group", declaration(count)))
            .await;

        if count == MAX_WORKER_DECLARATION_PAIRS {
            assert!(result.is_ok(), "256 pairs must be accepted: {result:?}");
            assert_eq!(network.sends.load(Ordering::SeqCst), 1);
        } else {
            assert_invalid_request(result, "worker.announce");
            assert_eq!(network.sends.load(Ordering::SeqCst), 0);
        }
    }
}

#[tokio::test]
async fn send_path_refuses_empty_declaration_functions() {
    let invalid = vec![WorkerFunction {
        function: String::new(),
        version: None,
    }];

    let network = Arc::new(CountingNetwork::default());
    let transport = Transport::new(network.clone(), "validation");
    assert_invalid_request(
        transport
            .send("task.acquire", acquire(invalid.clone()))
            .await,
        "task.acquire",
    );
    assert_eq!(network.sends.load(Ordering::SeqCst), 0);

    let network = Arc::new(CountingNetwork::default());
    let transport = Transport::new(network.clone(), "validation");
    assert_invalid_request(
        transport
            .send("worker.announce", announce("group", invalid))
            .await,
        "worker.announce",
    );
    assert_eq!(network.sends.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn send_path_refuses_an_empty_announce_group() {
    let network = Arc::new(CountingNetwork::default());
    let transport = Transport::new(network.clone(), "validation");

    assert_invalid_request(
        transport
            .send("worker.announce", announce("", Vec::new()))
            .await,
        "worker.announce",
    );
    assert_eq!(network.sends.load(Ordering::SeqCst), 0);
}
