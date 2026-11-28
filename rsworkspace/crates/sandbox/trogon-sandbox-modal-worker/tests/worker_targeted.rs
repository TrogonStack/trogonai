//! A worker with a dispatch ledger serves the dispatches and cleanups addressed to it alone from its first heartbeat
//! on, and keeps serving the shared lease subject while legacy dispatches are still sent there.

mod support;

use std::sync::Arc;
use std::time::Duration;

use async_nats::Client;
use futures::StreamExt;
use serde_json::{Value, json};
use support::*;
use tempfile::TempDir;
use tokio::task::JoinHandle;
use trogon_sandbox_contract::{ProviderKind, WorkerDispatchProtocol, WorkerHeartbeat, WorkerId};
use trogon_sandbox_modal_worker::{ModalWorker, ModalWorkerError};
use trogon_sandbox_protocol::{AttemptLedger, AuthorityConfig, AuthorityMode, INVALID_CLEANUP_SCOPE, subjects};

const WORKER: &str = "modal-worker-1";
const ATTEMPT: &str = "attempt-a";
const WAIT: Duration = Duration::from_secs(20);

struct Harness {
    _nats: Nats,
    _ledger: Option<TempDir>,
    client: Client,
    env: Env,
    worker_id: WorkerId,
    beat: WorkerHeartbeat,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: JoinHandle<Result<(), ModalWorkerError>>,
}

impl Harness {
    /// A running worker, with a dispatch ledger when `with_ledger`, once it published its first heartbeat.
    async fn start(with_ledger: bool) -> Boxed<Self> {
        let nats = Nats::start().await;
        let client = nats.client().await?;
        let env = Env::start()?;
        let worker_id = WorkerId::new(WORKER)?;
        let ledger = if with_ledger {
            let directory = tempfile::tempdir()?;
            env.provider.configure_dispatch_ledger(Arc::new(AttemptLedger::open(
                directory.path().join("ledger.sqlite3"),
                ProviderKind::Modal,
                Some(worker_id.clone()),
            )?))?;
            Some(directory)
        } else {
            None
        };
        let mut beats = client
            .subscribe(subjects::worker_heartbeat_filter(ProviderKind::Modal))
            .await?;
        client.flush().await?;
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let worker = ModalWorker::new(
            nats.client().await?,
            env.provider.clone(),
            worker_id.clone(),
            AuthorityConfig::new(AuthorityMode::Off),
        );
        let task = tokio::spawn(async move {
            worker
                .run(async {
                    let _ = stopped.await;
                })
                .await
        });
        let beat = tokio::time::timeout(WAIT, beats.next()).await?.ok_or("no heartbeat")?;
        Ok(Self {
            _nats: nats,
            _ledger: ledger,
            client,
            env,
            worker_id,
            beat: serde_json::from_slice(&beat.payload)?,
            stop: Some(stop),
            task,
        })
    }

    fn target(&self) -> Value {
        json!({"worker_id": self.worker_id.as_str(), "attempt_id": ATTEMPT, "epoch": 1})
    }

    /// Asks once, without retrying: a worker that heartbeats must already serve every subject.
    async fn request(&self, subject: String, body: &Value) -> Boxed<Value> {
        let reply =
            tokio::time::timeout(WAIT, self.client.request(subject, serde_json::to_vec(body)?.into())).await??;
        Ok(serde_json::from_slice(&reply.payload)?)
    }

    async fn dispatch(&self, lease: &str) -> Boxed<Value> {
        let body = json!({"lease_id": lease, "request": request_json(), "target": self.target()});
        self.request(subjects::worker_dispatch(ProviderKind::Modal, &self.worker_id), &body)
            .await
    }

    async fn cleanup(&self, lease: &str) -> Boxed<Value> {
        let body = json!({
            "identity": {"lease_id": lease, "provider": "modal", "target": self.target()},
            "intent": "release",
        });
        self.request(subjects::worker_cleanup(ProviderKind::Modal, &self.worker_id), &body)
            .await
    }

    async fn stop(mut self) -> TestResult {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        tokio::time::timeout(WAIT, self.task).await???;
        Ok(())
    }
}

#[tokio::test]
async fn a_targeted_dispatch_is_served_from_the_first_heartbeat_once_per_attempt() -> TestResult {
    let harness = Harness::start(true).await?;

    let granted = harness.dispatch("lease-1").await?;
    let again = harness.dispatch("lease-1").await?;

    assert_eq!(granted, again);
    assert_eq!(granted["attempt_id"], ATTEMPT, "{granted}");
    assert_eq!(granted["worker_id"], WORKER, "{granted}");
    assert_eq!(harness.env.api.with(|state| state.created.len()), 1);
    harness.stop().await
}

/// Without required signatures the worker cannot authorize a cleanup, so it does not announce targeted dispatch.
#[tokio::test]
async fn a_worker_whose_signatures_are_not_required_announces_legacy_dispatch() -> TestResult {
    let harness = Harness::start(true).await?;

    assert_eq!(harness.beat.dispatch_protocol, WorkerDispatchProtocol::Legacy);
    harness.stop().await
}

/// A cleanup ends the sandbox its receipt or tag names, so one that is not signed for exactly its assignment is
/// refused and ends nothing. The signed path is covered against the binary in `binary.rs`.
#[tokio::test]
async fn an_unsigned_targeted_cleanup_is_refused_and_ends_nothing() -> TestResult {
    let harness = Harness::start(true).await?;
    harness.dispatch("lease-1").await?;

    let refused = harness.cleanup("lease-1").await?;

    assert_eq!(refused["outcome"], "failed", "{refused}");
    assert_eq!(refused["message"], INVALID_CLEANUP_SCOPE, "{refused}");
    assert!(harness.env.api.with(|state| state.terminated.is_empty()));
    assert_eq!(harness.env.provider.current_leases().await, 1);
    harness.stop().await
}

#[tokio::test]
async fn a_worker_with_a_ledger_still_serves_legacy_dispatches() -> TestResult {
    let harness = Harness::start(true).await?;

    let granted = harness
        .request(
            subjects::provider_dispatch(ProviderKind::Modal),
            &json!({"lease_id": "legacy-lease", "request": request_json()}),
        )
        .await?;

    assert!(granted["sandbox_id"].is_string(), "{granted}");
    assert!(granted.get("attempt_id").is_none(), "{granted}");
    harness.stop().await
}

#[tokio::test]
async fn a_worker_without_a_ledger_does_not_answer_on_the_worker_subjects() -> TestResult {
    let harness = Harness::start(false).await?;
    let body = json!({"lease_id": "lease-1", "request": request_json(), "target": harness.target()});

    let unanswered = tokio::time::timeout(
        Duration::from_millis(500),
        harness.client.request(
            subjects::worker_dispatch(ProviderKind::Modal, &harness.worker_id),
            serde_json::to_vec(&body)?.into(),
        ),
    )
    .await;

    assert!(!matches!(unanswered, Ok(Ok(_))), "{unanswered:?}");
    assert_eq!(harness.env.api.with(|state| state.created.len()), 0);
    harness.stop().await
}
