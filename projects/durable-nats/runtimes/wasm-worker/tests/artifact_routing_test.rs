mod common;

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::guests::rollback_component;
use common::subscriptions::WorkerTask;
use common::{LiveServer, Path};
use durable_nats_sdk::codec;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::promises::PromiseClient;
use durable_nats_sdk::wire::Task;
use durable_nats_sdk::worker::{Registry, Worker, WorkerConfig};
use durable_nats_wasm_worker::{Capture, ModuleHash, Outcome, WasmWorker, MODULE_TAG};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};

const WAIT: Duration = Duration::from_secs(120);

// Only deployment-provided digests can select a file. The root tag is never a path.
#[derive(Clone)]
struct Artifacts(HashMap<String, PathBuf>);

impl Artifacts {
    fn read(&self, pin: &str) -> Result<Vec<u8>, &'static str> {
        let path = self.0.get(pin).ok_or("unknown digest")?;
        let bytes = fs::read(path).map_err(|_| "artifact unavailable")?;
        if ModuleHash::of(&bytes).as_str() != pin {
            return Err("artifact digest mismatch");
        }
        Ok(bytes)
    }

    fn restore(&self, bytes: &[u8]) {
        let path = &self.0[ModuleHash::of(bytes).as_str()];
        let staged = path.with_extension("staged");
        fs::write(&staged, bytes).unwrap();
        fs::rename(staged, path).unwrap();
    }
}

struct Deployment {
    failures: mpsc::Receiver<(String, &'static str)>,
    stop: oneshot::Sender<()>,
    worker: WorkerTask,
}

impl Deployment {
    async fn start(
        server: &LiveServer,
        transport: &Arc<Transport>,
        artifacts: Artifacts,
        pid: &str,
    ) -> Self {
        let (report, failures) = mpsc::channel(16);
        let mut registry = Registry::new();
        let client = transport.clone();
        registry.register("wf", move |ctx, args| {
            let transport = client.clone();
            let artifacts = artifacts.clone();
            let report = report.clone();
            async move {
                let root = PromiseClient::new(transport.clone())
                    .get(ctx.corr_id())
                    .await?;
                let pin = root
                    .tags
                    .get(MODULE_TAG)
                    .ok_or_else(|| ClientError::Transient("missing guest pin".into()))?;
                let bytes = artifacts.read(pin).map_err(|reason| {
                    let _ = report.try_send((root.id.clone(), reason));
                    ClientError::Transient(reason.into())
                })?;
                let guest = WasmWorker::new(&bytes, transport)?;
                let result = guest.execute(ctx, args).await?;
                Ok(result.tail.headers()?.apply(codec::encode(&result.output)?))
            }
        });

        let (delivery, cid) =
            common::subscriptions::delivery(&server.nats_url, transport.origin()).await;
        let worker = Worker::new(
            WorkerConfig::new(server.nats_url.clone(), "wasm", pid, 30_000),
            registry,
            transport.clone(),
            Arc::new(DependencyMap::new()),
        )
        .with_delivery_network(delivery);
        let (stop, shutdown) = oneshot::channel();
        let mut worker = tokio::spawn(async move {
            worker
                .start_until(async {
                    let _ = shutdown.await;
                })
                .await
        });
        server
            .wait_for_worker_tasks("wasm", [(pid, cid, &mut worker)])
            .await;
        Self {
            failures,
            stop,
            worker,
        }
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        timeout(WAIT, self.worker)
            .await
            .expect("worker did not drain")
            .unwrap()
            .unwrap();
    }
}

async fn wait_for_state(transport: &Transport, id: &str, expected: &str) -> Task {
    timeout(WAIT, async {
        loop {
            let response = transport.send("task.get", json!({"id": id})).await.unwrap();
            let task: Task = serde_json::from_value(response.data["task"].clone()).unwrap();
            if task.state == expected {
                return task;
            }
            assert_ne!(task.state, "fulfilled", "{id} settled before {expected}");
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{id} never reached {expected}"))
}

async fn rehearse(server: &LiveServer, path: Path) {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let origin = format!("artifacts-{path:?}-{}-{nonce}", std::process::id());
    let transport = server.transport(path, &origin).await;
    let promises = PromiseClient::new(transport.clone());
    let directory = tempfile::tempdir().unwrap();
    let old = rollback_component(1);
    let new = rollback_component(2);
    let old_pin = ModuleHash::of(&old);
    let new_pin = ModuleHash::of(&new);
    let artifacts = Artifacts(
        [&old_pin, &new_pin]
            .map(|pin| {
                let hex = pin.as_str().strip_prefix("sha256:").unwrap();
                (pin.as_str().to_owned(), directory.path().join(hex))
            })
            .into(),
    );
    artifacts.restore(&old);
    artifacts.restore(&new);

    let original = Deployment::start(server, &transport, artifacts.clone(), "rollout").await;
    for (id, pin) in [("before", &old_pin), ("during", &new_pin)] {
        WasmWorker::new(&artifacts.read(pin.as_str()).unwrap(), transport.clone())
            .unwrap()
            .start(id, "wf", 0)
            .await
            .unwrap();
        wait_for_state(&transport, id, "suspended").await;
    }
    original.stop().await;

    let mut replacement =
        Deployment::start(server, &transport, artifacts.clone(), "rollback").await;
    WasmWorker::new(
        &artifacts.read(old_pin.as_str()).unwrap(),
        transport.clone(),
    )
    .unwrap()
    .start("after", "wf", 0)
    .await
    .unwrap();
    wait_for_state(&transport, "after", "suspended").await;
    let runs = [
        ("before", &old_pin, 1),
        ("during", &new_pin, 2),
        ("after", &old_pin, 1),
    ];
    for (id, pin, _) in runs {
        let root = promises.get(id).await.unwrap();
        assert!(root.is_pending());
        assert_eq!(root.tags[MODULE_TAG], pin.as_str());
    }

    // Simulate loss of the old object and substitution of valid but wrong bytes for the new one.
    fs::remove_file(&artifacts.0[old_pin.as_str()]).unwrap();
    fs::write(&artifacts.0[new_pin.as_str()], &old).unwrap();
    promises
        .resolve("gate", codec::encode(&42i64).unwrap())
        .await
        .unwrap();
    let mut unseen = BTreeSet::from(runs.map(|(id, _, _)| id));
    timeout(WAIT, async {
        while !unseen.is_empty() {
            let (id, reason) = replacement.failures.recv().await.expect("worker exited");
            match id.as_str() {
                "before" | "after" => assert_eq!(reason, "artifact unavailable"),
                "during" => assert_eq!(reason, "artifact digest mismatch"),
                _ => panic!("unexpected run {id}"),
            }
            unseen.remove(id.as_str());
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no artifact failure observed for {unseen:?}"));
    for (id, _, _) in runs {
        assert!(promises.get(id).await.unwrap().is_pending());
    }
    artifacts.restore(&old);
    artifacts.restore(&new);

    for (id, pin, expected) in runs {
        let task = wait_for_state(&transport, id, "fulfilled").await;
        assert!(
            task.version >= 3,
            "expected suspension, failed lookup and recovery for {id}"
        );
        assert_eq!(task.attempt_count.unwrap_or_default(), 0);
        assert!(task.failure_class.is_none());
        assert!(task.next_retry_at.is_none());
        let root = promises.get(id).await.unwrap();
        assert!(root.is_resolved());
        assert_eq!(root.tags[MODULE_TAG], pin.as_str());
        assert_eq!(codec::decode::<i64>(&root.value).unwrap(), Some(expected));
        let capture = Capture::parse(&server.capture(&origin, id).await).unwrap();
        let bytes = artifacts.read(pin.as_str()).unwrap();
        assert_eq!(
            capture.replay(&bytes, None).await.original.outcome,
            Outcome::Match
        );
    }
    replacement.stop().await;
}

#[tokio::test]
#[ignore = "requires Docker and the engine"]
async fn broker_delivery_recovers_pinned_guests_after_artifact_restoration() {
    let server = LiveServer::start().await;
    for path in Path::ALL {
        rehearse(&server, path).await;
    }
}
