mod support;

use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};
use support::*;
use tokio::process::{Child, Command};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{DispatchAttemptId, LeaseEpoch, LeaseId, ProviderKind, TenantId, WorkerAuthorityRequest};
use trogon_sandbox_k8s_worker::{K8sVerb, WarmPool, WarmPoolConfig};
use trogon_sandbox_protocol::Provider;
use trogon_sandbox_protocol::{AUTH_HEADER, VerbScope, nats_transfer, subjects};
use trogon_sandbox_providers::K8sMicroVmConfig;

const BINARY: &str = env!("CARGO_BIN_EXE_trogon-sandbox-k8s-worker");
const UNUSED_NATS: &str = "nats://127.0.0.1:9";
/// Settings the binary reads that a test must not inherit from the machine running it.
const KNOBS: &[&str] = &[
    "SANDBOX_K8S_DISPATCH_STATE_DIR",
    "SANDBOX_DISPATCH_PUBLIC_KEYS",
    "SANDBOX_DISPATCH_VERIFY",
    "KUBECONFIG",
    "KUBERNETES_SERVICE_HOST",
    "SANDBOX_DISPATCH_FENCE_FILE",
    "SANDBOX_NATS_URL",
    "SANDBOX_K8S_NAMESPACE",
    "SANDBOX_IMAGE",
    "SANDBOX_POD_RUNTIME_CLASS",
    "SANDBOX_POD_RUNTIME_CLASS_MICRO_VM",
    "SANDBOX_POD_RUNTIME_CLASS_USER_SPACE_KERNEL",
    "SANDBOX_SERVICE_ACCOUNT",
    "SANDBOX_K8S_RESOURCE_NAMING",
    "SANDBOX_IMAGE_PULL_SECRETS",
    "SANDBOX_WORKER_MAX_CONCURRENT",
    "SANDBOX_SNAPSHOT_REGISTRY",
    "SANDBOX_OCI_INSECURE_REGISTRIES",
    "SANDBOX_COSIGN_PUBLIC_KEY",
    "SANDBOX_DIGEST_CACHE_SIZE",
    "SANDBOX_SNAPSHOT_REPOSITORY",
    "SANDBOX_K8S_WORKER_IDENTITY",
    "SANDBOX_K8S_PERSIST_ROLLBACK_STATE",
    "SANDBOX_WORKER_AUTHORITY",
    "SANDBOX_TERMINAL_REPLAY_BYTES",
    "SANDBOX_OTLP_ENDPOINT",
    "SANDBOX_METRICS_ADDR",
    "SANDBOX_K8S_HONOR_IMAGE_USER",
    "SANDBOX_K8S_GUEST_ARCHITECTURE",
    "SANDBOX_K8S_RECOVER_UNLABELED_LEASES",
];
const PROCESS_LIMIT: Duration = Duration::from_secs(90);

fn kubeconfig(directory: &Path, endpoint: &str) -> Boxed<PathBuf> {
    let path = directory.join("kubeconfig");
    let body = format!(
        "apiVersion: v1\nkind: Config\nclusters:\n- name: fake\n  cluster:\n    server: {endpoint}\n\
         contexts:\n- name: fake\n  context:\n    cluster: fake\n    user: fake\n    namespace: {NAMESPACE}\n\
         current-context: fake\nusers:\n- name: fake\n  user: {{}}\n"
    );
    std::fs::write(&path, body)?;
    Ok(path)
}

/// The binary with the required settings, the environment it would otherwise inherit cleared of its own knobs.
fn worker(nats_url: &str, kubeconfig: &Path) -> Command {
    let mut command = Command::new(BINARY);
    for name in KNOBS {
        command.env_remove(name);
    }
    command
        .env("SANDBOX_METRICS_ADDR", "127.0.0.1:0")
        .env("RUST_LOG", "off")
        .env("KUBECONFIG", kubeconfig)
        .env("SANDBOX_NATS_URL", nats_url)
        .env("SANDBOX_K8S_NAMESPACE", NAMESPACE)
        .env("SANDBOX_IMAGE", IMAGE)
        .env("SANDBOX_K8S_WORKER_IDENTITY", "worker-binary")
        .kill_on_drop(true);
    command
}

/// Runs the binary until it exits on its own and returns what it printed.
async fn finish(mut command: Command) -> Boxed<Output> {
    let child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    Ok(tokio::time::timeout(PROCESS_LIMIT, child.wait_with_output()).await??)
}

async fn rejected(command: Command, message: &str) -> TestResult {
    let output = finish(command).await?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "unexpected success");
    assert!(stderr.contains(message), "stderr lacks {message:?}: {stderr}");
    Ok(())
}

fn interrupt(child: &Child) -> TestResult {
    let pid = child.id().ok_or("the worker already exited")?;
    let status = std::process::Command::new("kill")
        .args(["-INT", &pid.to_string()])
        .status()?;
    assert!(status.success());
    Ok(())
}

/// Starts the binary and waits for its first heartbeat.
async fn serve(command: &mut Command, nats: &JetStreamTestServer) -> Boxed<(Child, Value)> {
    let client = nats.client().await;
    let mut beats = client
        .subscribe(subjects::worker_heartbeat_filter(ProviderKind::K8sMicroVm))
        .await?;
    trogon_nats::test_support::confirm_subscribed(&client).await?;
    let child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let message = tokio::time::timeout(Duration::from_secs(60), beats.next())
        .await?
        .ok_or("no heartbeat")?;
    Ok((child, serde_json::from_slice(&message.payload)?))
}

async fn stop(mut child: Child) -> Boxed<std::process::ExitStatus> {
    interrupt(&child)?;
    Ok(tokio::time::timeout(Duration::from_secs(60), child.wait()).await??)
}

#[tokio::test]
async fn the_first_heartbeat_reserves_a_slot_for_unfinished_cleanup_after_restart() -> TestResult {
    let world = World::persisting(K8sMicroVmConfig::new(NAMESPACE).with_worker_identity("worker-binary")).await?;
    let lease = lease_id("lease-incomplete");
    world.cluster.state().lose_job_create_reply = true;
    assert!(world.provider.lease(&lease_request()?, &lease).await.is_err());
    let name = world.cluster.names("jobs").pop().ok_or("missing preparing Job")?;
    let key = ("jobs".to_string(), name);
    world.cluster.state().objects.get_mut(&key).ok_or("missing Job")?["metadata"]["finalizers"] =
        json!(["fixture.example/cleanup"]);
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), world.cluster.endpoint())?;
    let url = format!("nats://{}", world.nats.address());
    let (child, beat) = serve(&mut worker(&url, &config), &world.nats).await?;
    assert_eq!(beat["capacity"]["current_leases"], 1);
    assert!(world.cluster.state().objects[&key]["metadata"]["deletionTimestamp"].is_string());
    assert!(stop(child).await?.success());

    world
        .cluster
        .state()
        .objects
        .get_mut(&key)
        .ok_or("Job deleted before finalization")?["metadata"]["finalizers"] = json!([]);
    let (child, beat) = serve(&mut worker(&url, &config), &world.nats).await?;
    assert_eq!(beat["capacity"]["current_leases"], 0);
    assert!(world.cluster.names("jobs").is_empty());
    assert!(stop(child).await?.success());
    Ok(())
}

#[tokio::test]
async fn a_full_run_serves_leases_and_stops_on_interrupt() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let cluster = Cluster::start().await?;
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), cluster.endpoint())?;
    let mut command = worker(&format!("nats://{}", nats.address()), &config);
    command
        .env("SANDBOX_WORKER_MAX_CONCURRENT", "3")
        .env("SANDBOX_K8S_GUEST_ARCHITECTURE", "arm64");
    let (child, beat) = serve(&mut command, &nats).await?;
    assert_eq!(beat["capacity"]["max_concurrent_leases"], 3, "{beat}");
    assert_eq!(
        beat["profile"]["placement"]["guest"],
        json!({"os": "linux", "architecture": "arm64", "execution_mode": "native"}),
        "{beat}"
    );

    let client = nats.client().await;
    let payload = json!({"lease_id": "lease-binary", "request": serde_json::to_value(lease_request()?)?});
    let reply = nats_transfer::request(
        &client,
        &subjects::provider_dispatch(ProviderKind::K8sMicroVm),
        serde_json::to_vec(&payload)?.into(),
        None,
        Duration::from_secs(30),
    )
    .await?;
    let reply: Value = serde_json::from_slice(&reply)?;
    assert!(
        reply.get("provider_error").is_none() && reply.get("decode_error").is_none(),
        "{reply}"
    );
    assert_eq!(cluster.state().jobs_created, 1);
    let status = stop(child).await?;
    assert!(status.success(), "{status}");
    Ok(())
}

#[tokio::test]
async fn a_run_with_insecure_registries_and_persisted_rollback_state_serves() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let cluster = Cluster::start().await?;
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), cluster.endpoint())?;
    let mut command = worker(&format!("nats://{}", nats.address()), &config);
    command
        .env("SANDBOX_OCI_INSECURE_REGISTRIES", "registry.local:5000,")
        .env("SANDBOX_K8S_PERSIST_ROLLBACK_STATE", "true");
    let (child, _) = serve(&mut command, &nats).await?;
    let status = stop(child).await?;
    assert!(status.success(), "{status}");
    Ok(())
}

#[tokio::test]
async fn a_missing_namespace_is_refused() -> TestResult {
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), "http://127.0.0.1:9")?;
    let mut command = worker(UNUSED_NATS, &config);
    command.env_remove("SANDBOX_K8S_NAMESPACE");
    rejected(command, "--k8s-namespace").await
}

#[tokio::test]
async fn an_invalid_worker_identity_is_refused() -> TestResult {
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), "http://127.0.0.1:9")?;
    let mut command = worker(UNUSED_NATS, &config);
    command.env("SANDBOX_K8S_WORKER_IDENTITY", "-not valid-");
    rejected(command, "not a valid Kubernetes label value").await
}

#[tokio::test]
async fn an_unreachable_nats_server_fails_quickly() -> TestResult {
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), "http://127.0.0.1:9")?;
    rejected(worker(UNUSED_NATS, &config), "Connect {").await
}

#[tokio::test]
async fn a_malformed_insecure_registry_is_refused() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), "http://127.0.0.1:9")?;
    let mut command = worker(&format!("nats://{}", nats.address()), &config);
    command.env("SANDBOX_OCI_INSECURE_REGISTRIES", "not a host!");
    let output = finish(command).await?;
    assert!(!output.status.success());
    Ok(())
}

#[tokio::test]
async fn an_unreadable_cosign_key_is_refused() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let cluster = Cluster::start().await?;
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), cluster.endpoint())?;
    let mut command = worker(&format!("nats://{}", nats.address()), &config);
    command.env("SANDBOX_COSIGN_PUBLIC_KEY", directory.path().join("absent.pem"));
    rejected(command, "Cosign(PublicKey").await
}

#[tokio::test]
async fn an_invalid_authority_mode_is_refused() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let cluster = Cluster::start().await?;
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), cluster.endpoint())?;
    let mut command = worker(&format!("nats://{}", nats.address()), &config);
    command.env("SANDBOX_WORKER_AUTHORITY", "sometimes");
    rejected(command, "sometimes").await
}

#[tokio::test]
async fn a_cluster_that_cannot_be_read_stops_recovery() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let cluster = Cluster::start().await?;
    cluster.state().forbid_reads.push("jobs".into());
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), cluster.endpoint())?;
    rejected(worker(&format!("nats://{}", nats.address()), &config), "Recovery").await
}

struct SignedWorker {
    client: async_nats::Client,
    signer: trogon_sandbox_protocol::DispatchSigner,
    worker: trogon_sandbox_contract::WorkerId,
}

impl SignedWorker {
    fn target(&self, attempt: &str) -> Value {
        json!({"worker_id":self.worker,"attempt_id":attempt,"epoch":1})
    }

    async fn dispatch(
        &self,
        lease: &str,
        attempt: &str,
        request: &trogon_sandbox_contract::LeaseRequest,
    ) -> Boxed<Value> {
        let body = json!({"lease_id":lease,"request":request,"target":self.target(attempt)});
        let signed = self
            .signer
            .sign_payload(&serde_json::to_vec(&body)?, trogon_sandbox_protocol::OP_LEASE_DISPATCH)?;
        let subject = subjects::worker_dispatch(ProviderKind::K8sMicroVm, &self.worker);
        let reply = tokio::time::timeout(
            PROCESS_LIMIT,
            self.client.send_request(
                subject,
                async_nats::Request::new()
                    .payload(signed.into())
                    .timeout(Some(PROCESS_LIMIT)),
            ),
        )
        .await??;
        Ok(serde_json::from_slice(&reply.payload)?)
    }

    async fn cleanup(&self, lease: &str, attempt: &str, signed_for: &str) -> Boxed<Value> {
        let subject = subjects::worker_cleanup(ProviderKind::K8sMicroVm, &self.worker);
        let body = json!({"identity":{"lease_id":lease,"provider":"k8s_micro_vm","target":self.target(attempt)},"intent":"release"});
        self.verb(subject, lease, signed_for, body).await
    }

    async fn verb(&self, subject: String, lease: &str, signed_for: &str, body: Value) -> Boxed<Value> {
        let scope = VerbScope {
            tenant: TenantId::new("tenant-a")?,
            lease_id: LeaseId::new(lease),
            worker_id: Some(self.worker.clone()),
            attempt_id: Some(DispatchAttemptId::new(signed_for)?),
            epoch: Some(LeaseEpoch::new(1)?),
        };
        let body = serde_json::to_vec(&body)?;
        let mut headers = async_nats::HeaderMap::new();
        headers.insert(AUTH_HEADER, self.signer.sign_verb(&subject, &body, &scope)?);
        let reply = self
            .client
            .send_request(
                subject,
                async_nats::Request::new()
                    .payload(body.into())
                    .headers(headers)
                    .timeout(Some(PROCESS_LIMIT)),
            )
            .await?;
        Ok(serde_json::from_slice(&reply.payload)?)
    }
}

async fn signed_command(nats: &JetStreamTestServer, config: &Path, directory: &Path) -> Boxed<(Command, SignedWorker)> {
    let mut command = worker(&format!("nats://{}", nats.address()), config);
    let api = SignedWorker {
        client: nats.client().await,
        signer: trogon_sandbox_protocol::DispatchSigner::new("k8s-test", [19; 32]),
        worker: trogon_sandbox_contract::WorkerId::new("worker-binary")?,
    };
    // An empty registry config keeps the run off the host's Docker credentials; the worker refuses a missing one.
    std::fs::write(directory.join("config.json"), "{}")?;
    command
        .env("DOCKER_CONFIG", directory)
        .env("SANDBOX_K8S_DISPATCH_STATE_DIR", directory)
        .env("SANDBOX_K8S_PERSIST_ROLLBACK_STATE", "true")
        .env("SANDBOX_DISPATCH_VERIFY", "require")
        .env(
            "SANDBOX_DISPATCH_PUBLIC_KEYS",
            format!("{}:{}", api.signer.key_id(), api.signer.public_key_b64()),
        );
    Ok((command, api))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signed_dispatch_replays_across_processes_and_cleans_only_its_recorded_uids() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let cluster = Cluster::start().await?;
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), cluster.endpoint())?;
    let (mut command, api) = signed_command(&nats, &config, directory.path()).await?;
    let (mut child, beat) = serve(&mut command, &nats).await?;
    assert_eq!(beat["dispatch_protocol"], "targeted_v1", "{beat}");
    let request = lease_request_with(json!({"network_policy":"deny_all"}))?;
    let (a, b) = tokio::try_join!(
        api.dispatch("lease-a", "attempt-a", &request),
        api.dispatch("lease-a", "attempt-a", &request)
    )?;
    assert_eq!(a["attempt_id"], "attempt-a", "{a}");
    assert_eq!(a, b);
    assert_eq!(cluster.state().jobs_created, 1);
    child.kill().await?;
    let empty_claim = tempfile::tempdir()?;
    let (mut unbound, _) = signed_command(&nats, &config, empty_claim.path()).await?;
    let (unbound_child, _) = serve(&mut unbound, &nats).await?;
    let refused = api.dispatch("lease-a", "attempt-a", &request).await?;
    assert!(refused["provider_error"].is_string(), "{refused}");
    let refused = api.cleanup("lease-a", "attempt-a", "attempt-a").await?;
    assert_ne!(refused["outcome"], "cleaned", "{refused}");
    assert_eq!(cluster.names("jobs").len(), 1);
    assert!(stop(unbound_child).await?.success());

    let (mut child, beat) = serve(&mut command, &nats).await?;
    assert_eq!(beat["capacity"]["current_leases"], 1);
    let replay = api.dispatch("lease-a", "attempt-a", &request).await?;
    assert_eq!(a, replay);
    assert_eq!(cluster.state().jobs_created, 1);
    let refused = api.cleanup("lease-a", "attempt-a", "foreign").await?;
    assert_ne!(refused["outcome"], "cleaned", "{refused}");
    assert_eq!(cluster.names("jobs").len(), 1);

    // Replace the Job and Secret under identical names and labels while the worker is down.
    child.kill().await?;
    let job = cluster.names("jobs").pop().ok_or("missing Job")?;
    let secret = cluster.names("secrets").pop().ok_or("missing Secret")?;
    {
        let mut state = cluster.state();
        for (kind, name) in [("jobs", &job), ("secrets", &secret)] {
            state
                .objects
                .get_mut(&(kind.into(), name.clone()))
                .ok_or("missing resource")?["metadata"]["uid"] = json!("replacement");
        }
    }
    let (child, _) = serve(&mut command, &nats).await?;
    let replay = api.dispatch("lease-a", "attempt-a", &request).await?;
    assert!(replay.get("sandbox_id").is_none(), "{replay}");
    let pod = cluster.names("pods").pop().ok_or("missing original Pod")?;
    let key = ("pods".to_owned(), pod);
    cluster.state().objects.get_mut(&key).ok_or("missing Pod")?["metadata"]["finalizers"] = json!(["example.com/hold"]);
    let failed = api.cleanup("lease-a", "attempt-a", "attempt-a").await?;
    assert_eq!(failed["outcome"], "failed", "{failed}");
    cluster
        .state()
        .objects
        .get_mut(&key)
        .ok_or("Pod was removed despite its finalizer")?["metadata"]["finalizers"] = json!([]);
    for _ in 0..2 {
        let cleaned = api.cleanup("lease-a", "attempt-a", "attempt-a").await?;
        assert_eq!(cleaned["outcome"], "cleaned", "{cleaned}");
    }
    assert_eq!(
        cluster.object("jobs", &job).ok_or("deleted replacement Job")?["metadata"]["uid"],
        "replacement"
    );
    assert_eq!(
        cluster.object("secrets", &secret).ok_or("deleted replacement Secret")?["metadata"]["uid"],
        "replacement"
    );
    assert!(cluster.names("pods").is_empty());
    assert!(cluster.names("networkpolicies").is_empty());
    assert!(stop(child).await?.success());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_targeted_warm_claim_survives_restart_and_rollback_to_a_cold_job() -> TestResult {
    let world = World::with(
        K8sMicroVmConfig::new(NAMESPACE).with_resource_naming(trogon_sandbox_providers::K8sResourceNaming::Sandbox),
        |parts| {
            Some(Arc::new(WarmPool::new(
                parts.inner.clone(),
                parts.oci.clone(),
                parts.digests.clone(),
                WarmPoolConfig {
                    max_pool_size_per_digest: 1,
                    max_total_warm: 1,
                    refill_per_pass: 1,
                    max_warming: 1,
                    max_idle_seconds: 3600,
                },
                IMAGE.into(),
                parts.registry.clone(),
                "snapshots/warm".into(),
                "gvisor".into(),
            )))
        },
    )
    .await?;
    let snapshot = seed_snapshot(&world.registry, "snapshots/warm", b"warm").await?;
    let next = seed_snapshot(&world.registry, "snapshots/rollback", b"rollback").await?;
    let pool = world.provider.warm_pool.as_ref().ok_or("missing pool")?;
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), world.cluster.endpoint())?;
    let (mut command, api) = signed_command(&world.nats, &config, directory.path()).await?;
    command
        .env("SANDBOX_OCI_INSECURE_REGISTRIES", &world.registry.address)
        .env("SANDBOX_WARM_POOL_REFILL_PER_PASS", "0");
    let (mut child, _) = serve(&mut command, &world.nats).await?;
    world.provider.digest_cache.insert(snapshot.digest.clone());
    pool.remember_source(&snapshot);
    pool.reconcile().await?;
    let warm = world.cluster.names("pods").pop().ok_or("no warm Pod")?;
    world
        .cluster
        .state()
        .objects
        .get_mut(&("pods".into(), warm.clone()))
        .ok_or("missing Pod")?["status"] = json!({"phase":"Running"});
    let request = lease_request_with(json!({"memory_mib":128,"image":{"kind":"snapshot","reference":snapshot,
        "parent":{"registry":"registry.example","repository":"sessions/python","tag":"1.0"}}}))?;
    let grant = api.dispatch("lease-warm", "warm-attempt", &request).await?;
    assert_eq!(grant["sandbox_id"], warm, "{grant}");
    assert_eq!(world.cluster.state().jobs_created, 0);
    child.kill().await?;
    let (mut child, beat) = serve(&mut command, &world.nats).await?;
    assert_eq!(beat["capacity"]["current_leases"], 1);
    assert_eq!(grant, api.dispatch("lease-warm", "warm-attempt", &request).await?);
    let rolled = api
        .verb(
            verb_subject(K8sVerb::Rollback, "lease-warm"),
            "lease-warm",
            "warm-attempt",
            json!({"lease_id":"lease-warm","snapshot":next}),
        )
        .await?;
    assert_eq!(rolled["outcome"], "done", "{rolled}");
    assert_eq!(world.cluster.state().jobs_created, 1);
    assert!(world.cluster.object("pods", &warm).is_none());
    child.kill().await?;
    let (child, _) = serve(&mut command, &world.nats).await?;
    assert_eq!(grant, api.dispatch("lease-warm", "warm-attempt", &request).await?);
    let cleaned = api.cleanup("lease-warm", "warm-attempt", "warm-attempt").await?;
    assert_eq!(cleaned["outcome"], "cleaned", "{cleaned}");
    for kind in ["jobs", "pods", "secrets", "networkpolicies"] {
        assert!(world.cluster.names(kind).is_empty(), "{kind}");
    }
    assert!(stop(child).await?.success());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_targeted_create_response_leaves_a_suspended_job_recoverable() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let cluster = Cluster::start().await?;
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), cluster.endpoint())?;
    let (mut command, api) = signed_command(&nats, &config, directory.path()).await?;
    let (mut child, _) = serve(&mut command, &nats).await?;
    cluster.state().lose_job_create_reply = true;
    let failed = api.dispatch("lost-create", "attempt-lost", &lease_request()?).await?;
    assert!(failed["provider_error"].is_string(), "{failed}");
    let name = cluster.names("jobs").pop().ok_or("no suspended Job")?;
    let job = cluster.object("jobs", &name).ok_or("missing Job")?;
    assert_eq!(job["spec"]["suspend"], true);
    assert!(
        job["metadata"]["finalizers"]
            .as_array()
            .is_some_and(|fs| fs.contains(&json!("sandbox.trogon.live/record-uid")))
    );
    child.kill().await?;
    let (child, _) = serve(&mut command, &nats).await?;
    let cleaned = api.cleanup("lost-create", "attempt-lost", "attempt-lost").await?;
    assert_eq!(cleaned["outcome"], "cleaned", "{cleaned}");
    assert!(cluster.names("jobs").is_empty());
    assert!(stop(child).await?.success());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cleanup_during_allocation_prevents_the_in_flight_grant() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let cluster = Cluster::start().await?;
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), cluster.endpoint())?;
    let (mut command, api) = signed_command(&nats, &config, directory.path()).await?;
    let (child, _) = serve(&mut command, &nats).await?;
    cluster.state().pod_phase = Some("Pending".into());
    let lease = "lease-racing";
    let attempt = "attempt-racing";
    let request = lease_request()?;
    let cleanup = async {
        until(|| !cluster.names("pods").is_empty()).await?;
        api.cleanup(lease, attempt, attempt).await
    };
    let allow_ready = async {
        let db = rusqlite::Connection::open_with_flags(
            directory.path().join("attempts.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        until(|| {
            db.query_row("SELECT phase FROM attempts WHERE attempt_id=?1", [attempt], |r| {
                r.get::<_, i32>(0)
            })
            .ok()
                == Some(2)
        })
        .await?;
        for ((kind, _), object) in cluster.state().objects.iter_mut() {
            if kind == "pods" {
                object["status"]["phase"] = json!("Running");
                object["status"]["containerStatuses"][0]["ready"] = json!(true);
            }
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let (grant, cleaned, ()) = tokio::try_join!(api.dispatch(lease, attempt, &request), cleanup, allow_ready)?;
    assert!(grant["provider_error"].is_string(), "{grant}");
    assert_eq!(cleaned["outcome"], "cleaned", "{cleaned}");
    assert!(cluster.names("jobs").is_empty());
    assert!(stop(child).await?.success());
    Ok(())
}

/// A targeted cleanup ends the lease's terminals before it reclaims the Job and Pod, as a cancel does: even when the
/// reclaim fails, the client gets its Exit frame instead of hanging on a sandbox that is going away.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_targeted_cleanup_ends_the_lease_terminals_before_reclaiming_its_resources() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let cluster = Cluster::start().await?;
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), cluster.endpoint())?;
    let (mut command, api) = signed_command(&nats, &config, directory.path()).await?;
    let (child, _) = serve(&mut command, &nats).await?;
    let request = lease_request_with(json!({"network_policy":"deny_all"}))?;
    let granted = api.dispatch("lease-t", "attempt-a", &request).await?;
    assert_eq!(granted["attempt_id"], "attempt-a", "{granted}");

    // The terminal's command stays open, so only the cleanup can end it.
    cluster.script(ExecScript::new(".sbx-term-term-1").hold());
    let terminal = trogon_sandbox_contract::TerminalId::new("term-1")?;
    let mut output = api.client.subscribe(subjects::terminal_output(&terminal)).await?;
    trogon_nats::test_support::confirm_subscribed(&api.client).await?;
    let opened = api
        .verb(
            subjects::provider_terminal(ProviderKind::K8sMicroVm, &LeaseId::new("lease-t")),
            "lease-t",
            "attempt-a",
            json!({"lease_id": "lease-t", "terminal_id": "term-1", "op": "open", "cols": 80, "rows": 24}),
        )
        .await?;
    assert_eq!(opened["outcome"], "opened", "{opened}");

    cluster.state().fail_deletes = 100;
    let failed = api.cleanup("lease-t", "attempt-a", "attempt-a").await?;
    assert_eq!(failed["outcome"], "failed", "{failed}");
    let ended = async {
        while let Some(message) = output.next().await {
            let frame: trogon_sandbox_contract::TerminalOutput = serde_json::from_slice(&message.payload)?;
            if let trogon_sandbox_contract::TerminalOutput::Exit { exit_code, .. } = frame {
                return Ok::<_, Box<dyn std::error::Error>>(exit_code);
            }
        }
        Err("the terminal output ended without an Exit frame".into())
    };
    // No exit code: the worker ended the session, the command did not exit.
    assert_eq!(tokio::time::timeout(Duration::from_secs(15), ended).await??, None);

    cluster.state().fail_deletes = 0;
    let cleaned = api.cleanup("lease-t", "attempt-a", "attempt-a").await?;
    assert_eq!(cleaned["outcome"], "cleaned", "{cleaned}");
    cluster.release();
    assert!(stop(child).await?.success());
    Ok(())
}

/// A dispatch store that can no longer be read still lets the heartbeat count the leases the worker serves, as the
/// shared held-lease count does, instead of reporting the replica full and taking it out of rotation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_dispatch_store_counts_only_the_served_leases() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let cluster = Cluster::start().await?;
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), cluster.endpoint())?;
    let (mut command, api) = signed_command(&nats, &config, directory.path()).await?;
    let (child, _) = serve(&mut command, &nats).await?;
    let granted = api.dispatch("lease-u", "attempt-a", &lease_request()?).await?;
    assert_eq!(granted["attempt_id"], "attempt-a", "{granted}");

    rusqlite::Connection::open(directory.path().join("attempts.sqlite3"))?
        .execute_batch("DROP TABLE k8s_allocations; DROP TABLE k8s_assignments;")?;
    let mut beats = api
        .client
        .subscribe(subjects::worker_heartbeat_filter(ProviderKind::K8sMicroVm))
        .await?;
    // The first beat may have been counted before the drop; the second cannot have been.
    for _ in 0..2 {
        let message = tokio::time::timeout(Duration::from_secs(30), beats.next())
            .await?
            .ok_or("no heartbeat")?;
        let beat: Value = serde_json::from_slice(&message.payload)?;
        assert_eq!(beat["capacity"]["current_leases"], 1, "{beat}");
    }
    assert!(stop(child).await?.success());
    Ok(())
}

/// Marks every Pod in the fixture ready or not ready.
fn set_pods_ready(cluster: &Cluster, ready: bool) {
    for ((kind, _), object) in cluster.state().objects.iter_mut() {
        if kind == "pods" {
            object["status"]["phase"] = json!(if ready { "Running" } else { "Pending" });
            object["status"]["containerStatuses"][0]["ready"] = json!(ready);
        }
    }
}

/// A lease whose Pod is not ready when the worker restarts, as after a node move, is served once its Pod is ready:
/// a redelivered dispatch returns its grant instead of refusing a lease the worker no longer serves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lease_whose_pod_was_not_ready_at_restart_is_served_once_it_is() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let cluster = Cluster::start().await?;
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), cluster.endpoint())?;
    let (mut command, api) = signed_command(&nats, &config, directory.path()).await?;
    let (mut child, _) = serve(&mut command, &nats).await?;
    let request = lease_request()?;
    let grant = api.dispatch("lease-moved", "attempt-a", &request).await?;
    assert_eq!(grant["attempt_id"], "attempt-a", "{grant}");
    child.kill().await?;

    set_pods_ready(&cluster, false);
    let (child, beat) = serve(&mut command, &nats).await?;
    assert_eq!(beat["capacity"]["current_leases"], 1, "{beat}");
    set_pods_ready(&cluster, true);
    assert_eq!(grant, api.dispatch("lease-moved", "attempt-a", &request).await?);

    let cleaned = api.cleanup("lease-moved", "attempt-a", "attempt-a").await?;
    assert_eq!(cleaned["outcome"], "cleaned", "{cleaned}");
    assert!(cluster.names("jobs").is_empty());
    assert!(stop(child).await?.success());
    Ok(())
}

/// A worker killed while an attempt is still starting leaves its Job behind. The redelivered dispatch is refused,
/// because that allocation can no longer finish, and the cleanup the broker sends for a refusal reclaims the Job.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attempt_interrupted_while_starting_is_refused_and_its_job_reclaimed() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let cluster = Cluster::start().await?;
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), cluster.endpoint())?;
    let (mut command, api) = signed_command(&nats, &config, directory.path()).await?;
    let (mut child, _) = serve(&mut command, &nats).await?;
    cluster.state().pod_phase = Some("Pending".into());
    let request = lease_request()?;
    tokio::select! {
        reply = api.dispatch("lease-cut", "attempt-a", &request) => {
            return Err(format!("the dispatch was answered before the worker stopped: {reply:?}").into());
        }
        started = until(|| !cluster.names("pods").is_empty()) => started?,
    }
    child.kill().await?;

    cluster.state().pod_phase = None;
    set_pods_ready(&cluster, true);
    let (child, _) = serve(&mut command, &nats).await?;
    let refused = api.dispatch("lease-cut", "attempt-a", &request).await?;
    assert!(refused["provider_error"].is_string(), "{refused}");
    let cleaned = api.cleanup("lease-cut", "attempt-a", "attempt-a").await?;
    assert_eq!(cleaned["outcome"], "cleaned", "{cleaned}");
    for kind in ["jobs", "pods", "secrets"] {
        assert!(cluster.names(kind).is_empty(), "{kind}");
    }
    assert!(stop(child).await?.success());
    Ok(())
}

/// A restart queues an attempt it cannot adopt for cleanup, and its first authority check tells the broker so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_reports_the_attempt_it_lost_on_its_authority_check() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let cluster = Cluster::start().await?;
    let directory = tempfile::tempdir()?;
    let config = kubeconfig(directory.path(), cluster.endpoint())?;
    let (mut command, api) = signed_command(&nats, &config, directory.path()).await?;
    let (mut child, _) = serve(&mut command, &nats).await?;
    cluster.state().lose_job_create_reply = true;
    let failed = api.dispatch("lease-lost", "attempt-lost", &lease_request()?).await?;
    assert!(failed["provider_error"].is_string(), "{failed}");
    child.kill().await?;
    let mut checks = api
        .client
        .subscribe(subjects::worker_authority_check(&api.worker))
        .await?;
    trogon_nats::test_support::confirm_subscribed(&api.client).await?;

    let (child, _) = serve(&mut command, &nats).await?;

    let check = tokio::time::timeout(PROCESS_LIMIT, checks.next())
        .await?
        .ok_or("no authority check")?;
    let check: WorkerAuthorityRequest = serde_json::from_slice(&check.payload)?;
    let identity = json!({"lease_id":"lease-lost","provider":"k8s_micro_vm","target":api.target("attempt-lost")});
    assert_eq!(serde_json::to_value(&check.lost)?, json!([identity]));
    assert!(stop(child).await?.success());
    Ok(())
}
