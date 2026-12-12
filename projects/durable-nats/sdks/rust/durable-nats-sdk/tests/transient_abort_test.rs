//! A call that fails on the server or the network is reported as that
//! failure, never as an unconsumed journal. Runs against `LocalNetwork`.

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::{
    attempt_aborted, ensure_journal_consumed, ChildIdSequencer, DurableEngine, EffectsCache,
};
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::{LocalNetwork, Network, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::worker::Registry;
use futures::Stream;

#[derive(Clone, Copy)]
enum Fault {
    Server,
    Network,
    Timeout,
}

struct FaultyNetwork {
    inner: LocalNetwork,
    armed: AtomicBool,
    fault: Fault,
}

#[async_trait]
impl Network for FaultyNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        if self.armed.load(Ordering::SeqCst) && request_json.contains("\"kind\":\"promise.create\"")
        {
            return Err(match self.fault {
                Fault::Server => ClientError::ServerError {
                    code: 503,
                    message: "injected".into(),
                },
                Fault::Network => ClientError::NetworkError(anyhow::anyhow!("injected")),
                Fault::Timeout => ClientError::AwaitTimeout,
            });
        }
        self.inner.send(request_json).await
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.inner.subscribe(subject).await
    }

    fn new_inbox(&self) -> String {
        self.inner.new_inbox()
    }
}

async fn sleep_with_failing_create(fault: Fault) -> ClientError {
    let network = Arc::new(FaultyNetwork {
        inner: LocalNetwork::new(),
        armed: AtomicBool::new(false),
        fault,
    });
    let transport = Arc::new(Transport::new(network.clone(), "test"));
    let promises = PromiseClient::new(transport.clone());
    promises
        .create(CreateOptions::new("wf", i64::MAX).tag("workflow:fn", "wf"))
        .await
        .unwrap();
    for id in ["wf/0", "wf/1"] {
        promises
            .create(
                CreateOptions::new(id, i64::MAX)
                    .tag("workflow:timer", "true")
                    .tag("workflow:branch", "wf"),
            )
            .await
            .unwrap();
    }

    let cache = Arc::new(EffectsCache::new());
    DurableEngine::new(transport.clone())
        .load_cache("wf", &cache)
        .await
        .unwrap();
    let sequencer = Arc::new(ChildIdSequencer::new());
    let ctx = Context::new(
        "wf",
        0,
        0,
        cache.clone(),
        sequencer.clone(),
        Arc::new(Registry::new()),
        transport,
        Arc::new(DependencyMap::new()),
    );

    network.armed.store(true, Ordering::SeqCst);
    let result = ctx.sleep(Duration::from_secs(3600)).await;
    ensure_journal_consumed(result, "wf", &cache, &sequencer)
        .await
        .unwrap_err()
}

#[tokio::test]
async fn a_server_error_in_sleep_is_not_an_unconsumed_journal() {
    let error = sleep_with_failing_create(Fault::Server).await;
    assert!(
        matches!(error, ClientError::ServerError { code: 503, .. }),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_network_error_in_sleep_is_not_an_unconsumed_journal() {
    let error = sleep_with_failing_create(Fault::Network).await;
    assert!(matches!(error, ClientError::NetworkError(_)), "{error:?}");
}

#[tokio::test]
async fn a_timeout_in_sleep_is_not_an_unconsumed_journal() {
    let error = sleep_with_failing_create(Fault::Timeout).await;
    assert!(matches!(error, ClientError::AwaitTimeout), "{error:?}");
}

fn aborted_sequencer() -> ChildIdSequencer {
    let sequencer = ChildIdSequencer::new();
    sequencer.mark_aborted();
    sequencer
}

#[test]
fn a_swallowed_infrastructure_failure_releases_the_attempt() {
    let result: Result<&str> = Ok("early");
    assert!(attempt_aborted(&result, &aborted_sequencer()));
}

#[test]
fn a_different_error_after_an_infrastructure_failure_releases_the_attempt() {
    let result: Result<&str> = Err(ClientError::Rejected("user".into()));
    assert!(attempt_aborted(&result, &aborted_sequencer()));
}

#[test]
fn an_infrastructure_failure_releases_the_attempt() {
    let result: Result<&str> = Err(ClientError::AwaitTimeout);
    assert!(attempt_aborted(&result, &aborted_sequencer()));
}

#[test]
fn a_suspension_is_not_released_as_an_infrastructure_failure() {
    let result: Result<&str> = Err(ClientError::NetworkError(anyhow::anyhow!("task suspended")));
    assert!(!attempt_aborted(&result, &aborted_sequencer()));
}

#[test]
fn an_attempt_without_an_infrastructure_failure_is_settled() {
    let result: Result<&str> = Ok("done");
    assert!(!attempt_aborted(&result, &ChildIdSequencer::new()));
    let result: Result<&str> = Err(ClientError::Rejected("user".into()));
    assert!(!attempt_aborted(&result, &ChildIdSequencer::new()));
}
