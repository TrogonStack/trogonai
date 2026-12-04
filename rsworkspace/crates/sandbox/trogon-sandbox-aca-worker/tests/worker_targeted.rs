//! A worker with a dispatch ledger serves the dispatches and cleanups addressed to it alone, and keeps serving the
//! shared lease subject while legacy dispatches are still sent there.

mod support;

use std::sync::Arc;
use std::time::Duration;

use async_nats::Client;
use bytes::Bytes;
use serde_json::{Value, json};
use support::TestResult;
use support::lease::Lease;
use support::provider::Fixture;
use tempfile::TempDir;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_aca_worker::{WorkerError, run_worker};
use trogon_sandbox_contract::{ProviderKind, WorkerId};
use trogon_sandbox_protocol::subjects::{self, provider_dispatch};
use trogon_sandbox_protocol::{AttemptLedger, INVALID_CLEANUP_SCOPE};

type Boxed = Box<dyn std::error::Error>;

const WORKER: &str = "aca-worker-1";
const ATTEMPT: &str = "attempt-a";
const WAIT: Duration = Duration::from_secs(15);
const KIND: ProviderKind = ProviderKind::AzureContainerApps;

struct Harness {
    _server: JetStreamTestServer,
    _ledger: Option<TempDir>,
    client: Client,
    cancel: CancellationToken,
    worker: JoinHandle<Result<(), WorkerError>>,
    fixture: Fixture,
    worker_id: WorkerId,
}

impl Harness {
    /// A running worker, with a dispatch ledger when `with_ledger`, once it serves every subject.
    async fn start(with_ledger: bool) -> Result<Self, Boxed> {
        let server = JetStreamTestServer::start().await;
        let client = server.client().await;
        let fixture = Fixture::new()?;
        let worker_id = WorkerId::new(WORKER)?;
        let ledger = if with_ledger {
            let directory = tempfile::tempdir()?;
            fixture
                .provider
                .configure_dispatch_ledger(Arc::new(AttemptLedger::open(
                    directory.path().join("ledger.sqlite3"),
                    KIND,
                    Some(worker_id.clone()),
                )?))?;
            Some(directory)
        } else {
            None
        };
        let cancel = CancellationToken::new();
        let worker = tokio::spawn(run_worker(
            client.clone(),
            fixture.provider.clone(),
            worker_id.clone(),
            cancel.clone(),
        ));
        tokio::time::timeout(WAIT, fixture.provider.wait_ready()).await?;
        Ok(Self {
            _server: server,
            _ledger: ledger,
            client,
            cancel,
            worker,
            fixture,
            worker_id,
        })
    }

    fn target(&self) -> Value {
        json!({"worker_id": self.worker_id.as_str(), "attempt_id": ATTEMPT, "epoch": 1})
    }

    /// Asks once, without retrying: a worker marked ready must already serve every subject.
    async fn request(&self, subject: String, body: &Value) -> Result<Value, Boxed> {
        let reply = tokio::time::timeout(
            WAIT,
            self.client.request(subject, Bytes::from(serde_json::to_vec(body)?)),
        )
        .await??;
        Ok(serde_json::from_slice(&reply.payload)?)
    }

    async fn dispatch(&self, lease: &str) -> Result<Value, Boxed> {
        let body = json!({"lease_id": lease, "request": Lease::empty().json(), "target": self.target()});
        self.request(subjects::worker_dispatch(KIND, &self.worker_id), &body)
            .await
    }

    async fn cleanup(&self, lease: &str) -> Result<Value, Boxed> {
        let body = json!({
            "identity": {"lease_id": lease, "provider": "azure_container_apps", "target": self.target()},
            "intent": "release",
        });
        self.request(subjects::worker_cleanup(KIND, &self.worker_id), &body)
            .await
    }

    async fn stop(self) -> TestResult {
        self.cancel.cancel();
        tokio::time::timeout(WAIT, self.worker).await???;
        Ok(())
    }
}

#[tokio::test]
async fn a_targeted_dispatch_is_served_on_the_worker_subject_once_per_attempt() -> TestResult {
    let harness = Harness::start(true).await?;

    let granted = harness.dispatch("lease-1").await?;
    let again = harness.dispatch("lease-1").await?;

    assert_eq!(granted, again);
    assert_eq!(granted["attempt_id"], ATTEMPT, "{granted}");
    assert_eq!(granted["worker_id"], WORKER, "{granted}");
    assert_eq!(harness.fixture.provider.active_lease_count().await, 1);
    harness.stop().await
}

/// A cleanup deletes the session its receipt names, so one that is not signed for exactly its assignment is refused
/// and deletes nothing. The signed path is covered against the binary in `targeted_process.rs`.
#[tokio::test]
async fn an_unsigned_targeted_cleanup_is_refused_and_deletes_nothing() -> TestResult {
    let harness = Harness::start(true).await?;
    harness.dispatch("lease-1").await?;

    let refused = harness.cleanup("lease-1").await?;

    assert_eq!(refused["outcome"], "failed", "{refused}");
    assert_eq!(refused["message"], INVALID_CLEANUP_SCOPE, "{refused}");
    assert!(harness.fixture.aca.deleted().is_empty());
    assert_eq!(harness.fixture.provider.active_lease_count().await, 1);
    harness.stop().await
}

#[tokio::test]
async fn a_worker_with_a_ledger_still_serves_legacy_dispatches() -> TestResult {
    let harness = Harness::start(true).await?;

    let granted = harness
        .request(
            provider_dispatch(KIND),
            &json!({"lease_id": "legacy-lease", "request": Lease::empty().json()}),
        )
        .await?;

    assert!(granted["sandbox_id"].is_string(), "{granted}");
    assert!(granted.get("attempt_id").is_none(), "{granted}");
    harness.stop().await
}

#[tokio::test]
async fn a_worker_without_a_ledger_does_not_answer_on_the_worker_subjects() -> TestResult {
    let harness = Harness::start(false).await?;
    let body = json!({"lease_id": "lease-1", "request": Lease::empty().json(), "target": harness.target()});

    let unanswered = tokio::time::timeout(
        Duration::from_millis(500),
        harness.client.request(
            subjects::worker_dispatch(KIND, &harness.worker_id),
            Bytes::from(serde_json::to_vec(&body)?),
        ),
    )
    .await;

    assert!(!matches!(unanswered, Ok(Ok(_))), "{unanswered:?}");
    assert!(harness.fixture.aca.sessions().is_empty());
    harness.stop().await
}
