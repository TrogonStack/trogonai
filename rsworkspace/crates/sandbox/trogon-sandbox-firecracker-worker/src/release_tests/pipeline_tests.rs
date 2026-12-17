//! The whole release path over a real NATS server and the real snapshot builder binary: the
//! broker grants a lease to this worker, releases it, the builder captures and publishes a
//! protected snapshot, and the broker restores and forks new leases from it.
//!
//! Every process keeps the production defaults: dispatches are signed and required, and a restore
//! needs a signature. The worker reads its dispatch verifier from the environment once per process,
//! so the test re-runs itself in a child that has the dispatch keys set.

use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};

use anyhow::{Context, bail, ensure};
use futures::StreamExt;
use trogon_nats::test_support::ConfigFileTestServer;
use trogon_sandbox_broker::active_lease::{ActiveLeaseStore, InMemoryActiveLeaseStore};
use trogon_sandbox_broker::core::{BrokerConfig, BrokerCore, InMemoryDriveStore};
use trogon_sandbox_broker::digest_pinning::InMemorySnapshotPinStore;
use trogon_sandbox_broker::host_import_policy::InMemoryHostImportPolicy;
use trogon_sandbox_broker::host_mount_policy::InMemoryHostMountAllowList;
use trogon_sandbox_broker::idempotency::InMemoryIdempotencyStore;
use trogon_sandbox_broker::image_policy::InMemoryImageAllowList;
use trogon_sandbox_broker::limits::InMemoryTenantLimits;
use trogon_sandbox_broker::metrics::BrokerMetrics;
use trogon_sandbox_broker::named_lease::InMemoryNamedLeaseStore;
use trogon_sandbox_broker::nats_bus::NatsBus;
use trogon_sandbox_broker::quota::InMemoryQuotaStore;
use trogon_sandbox_broker::resolved_digest::InMemoryResolvedDigestStore;
use trogon_sandbox_broker::signing_bus;
use trogon_sandbox_broker::snapshot_capture_status::{NatsKvSnapshotCaptureStatusStore, SnapshotCaptureStatusStore};
use trogon_sandbox_broker::snapshot_tag::{InMemorySnapshotTagAuditor, InMemorySnapshotTagStore};
use trogon_sandbox_broker::worker_registry::InMemoryWorkerRegistry;
use trogon_sandbox_cosign::{CosignSigner, CosignVerifier, attach_cosign_signature, generate_test_key_pair};
use trogon_sandbox_protocol::{
    DispatchSigner, ENV_FENCE_FILE, ENV_PUBLIC_KEYS, ENV_PUBLIC_KEYS_FILE, ENV_SIGNING_KEY, ENV_SIGNING_KEY_FILE,
    ENV_VERIFY_MODE, UnsignedDispatch, subjects,
};
use trogon_std::env::{ReadEnv, SystemEnv};

use super::*;
use crate::config::{SnapshotConfig, SnapshotDir};

const BUILDER_ENV: &str = "SANDBOX_TEST_SNAPSHOT_BUILDER";
const REAL_SCANNER_ENV: &str = "SANDBOX_TEST_REAL_TRIVY";
/// Names the file the child run writes once the pipeline passed.
const PASSED_ENV: &str = "SANDBOX_TEST_PIPELINE_PASSED";
const KMS_URI: &str = "awskms:///alias/release-test";

/// A child process that is killed and reaped when the test lets go of it, whether it passes or not.
struct OwnedProcess(Child);

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Waits until the snapshot builder reads the lease release stream, which it creates when absent.
async fn wait_release_consumer(client: &async_nats::Client) -> anyhow::Result<()> {
    let jetstream = async_nats::jetstream::new(client.clone());
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Ok(mut stream) = jetstream.get_stream(subjects::LEASE_RELEASE_STREAM).await
                && stream.info().await.is_ok_and(|info| info.state.consumer_count > 0)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .context("the snapshot builder never read the lease release stream")
}

fn broker(
    client: async_nats::Client,
    registry: Arc<InMemoryWorkerRegistry>,
    artifact_registry: &str,
) -> anyhow::Result<BrokerCore> {
    let active_leases: Arc<dyn ActiveLeaseStore> = Arc::new(InMemoryActiveLeaseStore::new());
    // Signing is wired with the broker service's own calls, for dispatches, cancels and cleanups.
    let bus = signing_bus::wrap_from_env(
        &SystemEnv,
        UnsignedDispatch::Refused,
        NatsBus::new(client),
        &active_leases,
    )?;
    Ok(BrokerCore::new(
        bus,
        Arc::new(InMemoryQuotaStore::new()),
        Arc::new(InMemoryIdempotencyStore::new()),
        active_leases,
        Arc::new(InMemoryImageAllowList::new()),
        Arc::new(InMemoryHostMountAllowList::new()),
        Arc::new(InMemoryHostImportPolicy::new()),
        Arc::new(InMemoryTenantLimits::new()),
        registry,
        InMemorySnapshotPinStore::new(),
        Arc::new(InMemorySnapshotTagStore::new(Arc::new(
            InMemorySnapshotTagAuditor::new(),
        ))),
        Arc::new(InMemoryResolvedDigestStore::new()),
        Arc::new(InMemoryDriveStore::new()),
        Arc::new(InMemoryNamedLeaseStore::new()),
        BrokerConfig {
            default_cpu_cap: 3600,
            default_wall_cap: 7200,
            enforce_image_allowlist: false,
            enforce_worker_registry: false,
            default_max_cpu_per_request: 3600,
            default_max_memory_mib_per_request: 8192,
            default_active_lease_cap: 8,
            default_snapshot_caps: trogon_sandbox_broker::quota::SnapshotCaps::default(),
            default_prewarm_count_cap: trogon_sandbox_broker::quota::QuotaLimits::built_in().prewarm_count,
            default_prewarm_cpu_cap: trogon_sandbox_broker::quota::QuotaLimits::built_in().prewarm_cpu,
            snapshot_registry: artifact_registry.into(),
            provider_dispatch_timeout: Duration::from_secs(20),
            lease_acquire_wait: Duration::from_secs(20),
        },
        BrokerMetrics::new()?,
    )
    .with_dispatch_signer_from_env(&SystemEnv, UnsignedDispatch::Refused)?)
}

fn granted(response: LeaseResponse, step: &str) -> anyhow::Result<LeaseGranted> {
    match response {
        LeaseResponse::Granted(granted) => Ok(granted),
        other => bail!("{step}: {other:?}"),
    }
}

/// A Debian-looking root filesystem image with a package database a scanner can read.
fn base_image(root: &std::path::Path) -> anyhow::Result<std::path::PathBuf> {
    let source = root.join("image-tree");
    std::fs::create_dir_all(source.join("var/lib/dpkg"))?;
    std::fs::create_dir_all(source.join("etc"))?;
    std::fs::write(
        source.join("etc/os-release"),
        "PRETTY_NAME=\"Debian GNU/Linux 13 (trixie)\"\nNAME=\"Debian GNU/Linux\"\nID=debian\nVERSION_ID=13\nVERSION_CODENAME=trixie\n",
    )?;
    std::fs::write(source.join("etc/debian_version"), "13.0\n")?;
    std::fs::write(
        source.join("var/lib/dpkg/status"),
        "Package: base-files\nStatus: install ok installed\nArchitecture: amd64\nVersion: 13.8\n\n",
    )?;
    let base = root.join("base.ext4");
    std::fs::File::create(&base)?.set_len(32 * 1024 * 1024)?;
    ensure!(
        Command::new("mkfs.ext4")
            .args(["-q", "-F", "-d"])
            .arg(&source)
            .arg(&base)
            .status()?
            .success(),
        "mkfs.ext4 could not build the base image"
    );
    Ok(base)
}

fn write_tool(tools: &std::path::Path, name: &str, script: &str) -> anyhow::Result<()> {
    let tool = tools.join(name);
    std::fs::write(&tool, format!("#!/bin/sh\nset -eu\n{script}"))?;
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Stand-ins for the programs the builder runs from `PATH`. The scanner and the bill of materials
/// generator prove the builder handed them the captured disk's package database and never the
/// captured memory. The signer records what it was asked to sign, for the test to sign in its place.
fn fake_tools(tools: &std::path::Path, real_scanner: bool) -> anyhow::Result<()> {
    std::fs::create_dir(tools)?;
    if !real_scanner {
        write_tool(
            tools,
            "trivy",
            "test \"$1\" = rootfs\ntest -f \"$2/var/lib/dpkg/status\"\ngrep -q 'Package: base-files' \"$2/var/lib/dpkg/status\"\ntest ! -e \"$2/snapshot.memory\"\nprintf 'package-database-seen' > \"$SANDBOX_TEST_SCANNED\"\nprintf '{\"SchemaVersion\":2,\"Results\":[]}'\n",
        )?;
    }
    write_tool(
        tools,
        "syft",
        "test -f \"$1/var/lib/dpkg/status\"\ntest ! -e \"$1/snapshot.memory\"\nprintf '{\"bomFormat\":\"CycloneDX\",\"specVersion\":\"1.6\"}'\n",
    )?;
    write_tool(
        tools,
        "cosign",
        "printf '%s\\n' \"$@\" > \"$SANDBOX_TEST_SIGN_REQUEST\"\n",
    )
}

#[test]
#[ignore = "requires Linux, Docker, mkfs.ext4, and SANDBOX_TEST_SNAPSHOT_BUILDER pointing to the built trogon-sandbox-snapshot-builder binary"]
fn broker_release_builder_protected_publication_and_new_lease_restore() -> anyhow::Result<()> {
    if let Some(passed) = SystemEnv.var_os(PASSED_ENV) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(90), pipeline())
                    .await
                    .context("release pipeline deadline")?
            })?;
        std::fs::write(passed, [])?;
        return Ok(());
    }
    run_with_dispatch_keys("broker_release_builder_protected_publication_and_new_lease_restore")
}

/// Runs `test` again in a child process whose environment requires signed dispatches.
fn run_with_dispatch_keys(test: &str) -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let passed = directory.path().join("passed");
    let (seed, public) = DispatchSigner::generate_keypair_b64();
    let (_, module) = module_path!().split_once("::").context("the test module has a crate")?;
    let status = Command::new(std::env::current_exe()?)
        .arg(format!("{module}::{test}"))
        .args(["--exact", "--ignored", "--nocapture"])
        .env_remove(ENV_SIGNING_KEY_FILE)
        .env_remove(ENV_PUBLIC_KEYS_FILE)
        .env(ENV_VERIFY_MODE, "require")
        .env(ENV_PUBLIC_KEYS, format!("k1:{public}"))
        .env(ENV_SIGNING_KEY, seed)
        .env(ENV_FENCE_FILE, directory.path().join("fence.jsonl"))
        .env(PASSED_ENV, &passed)
        .status()?;
    ensure!(status.success(), "the child run failed: {status}");
    ensure!(passed.exists(), "the child run did not run {test}");
    Ok(())
}

async fn pipeline() -> anyhow::Result<()> {
    let program = SystemEnv
        .var(BUILDER_ENV)
        .with_context(|| format!("set {BUILDER_ENV} to the built builder binary"))?;
    let root = tempfile::tempdir()?;
    let registry = Registry::start().await?;
    let launcher = Arc::new(FakeLauncher::default());
    let (signing_key, public_key) = generate_test_key_pair()?;
    let verifier = CosignVerifier::from_pem(public_key).with_insecure_registries(vec![registry.address.clone()]);
    let provider = Arc::new(
        provider_config(
            root.path(),
            &registry,
            |config| {
                config.restore_signature.verifier = Some(verifier);
                // A fork boots the worker's own held checkpoint, which only a snapshot dir keeps.
                config.snapshots = Some(SnapshotConfig::new(SnapshotDir::new(root.path().join("snapshots"))));
            },
            launcher.clone(),
        )
        .await?,
    );
    let expected_disk = hash(&tokio::fs::read(base_image(root.path())?).await?);

    let nats = ConfigFileTestServer::start("max_payload: 65536\njetstream { store_dir: \"/tmp/nats\" }\n", &[]).await;
    let client = async_nats::connect(nats.address()).await?;
    let mut heartbeats = client
        .subscribe(subjects::worker_heartbeat_filter(ProviderKind::Firecracker))
        .await?;
    let mut published = client.subscribe(subjects::SNAPSHOT_PUBLISHED).await?;
    trogon_nats::test_support::confirm_subscribed(&client).await?;
    let worker_id = provider.dispatch_ledger().await?.worker_id().clone();
    let stop = tokio_util::sync::CancellationToken::new();
    let worker = tokio::spawn(crate::worker::run(
        client.clone(),
        async_nats::jetstream::new(client.clone()),
        provider.clone(),
        worker_id,
        stop.clone(),
        &SystemEnv,
    ));
    let heartbeat = tokio::time::timeout(Duration::from_secs(10), heartbeats.next())
        .await
        .context("the worker never sent a heartbeat")?
        .context("the heartbeat subscription closed")?;
    let workers = InMemoryWorkerRegistry::new(Duration::from_secs(120));
    workers.inject(serde_json::from_slice(&heartbeat.payload)?).await;

    let tools = root.path().join("tools");
    let scanned = root.path().join("scanned");
    let sign_request = root.path().join("sign-request");
    let real_scanner = SystemEnv.var(REAL_SCANNER_ENV).as_deref() == Ok("1");
    fake_tools(&tools, real_scanner)?;
    let path = SystemEnv.var("PATH").unwrap_or_default();
    let mut builder_command = Command::new(program);
    builder_command
        .args([
            "--nats-url",
            nats.address(),
            "--registry-url",
            &registry.address,
            "--oci-insecure-registries",
            &registry.address,
            "--metrics-addr",
            "127.0.0.1:0",
            "--cosign-kms-uri",
            KMS_URI,
        ])
        .env("PATH", format!("{}:{path}", tools.display()))
        .env("SANDBOX_TEST_SCANNED", &scanned)
        .env("SANDBOX_TEST_SIGN_REQUEST", &sign_request)
        .env("RUST_LOG", "info")
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    let _builder = OwnedProcess(builder_command.spawn()?);
    wait_release_consumer(&client).await?;

    let broker = broker(client.clone(), workers, &registry.address)?;
    let source = granted(broker.handle_lease_request(request()?).await, "initial lease")?;
    broker
        .handle_cancel(source.lease_id.clone(), LeaseReleasedReason::Cancelled)
        .await?;
    ensure!(
        !provider.holds_lease(&source.lease_id).await,
        "the released lease is still held"
    );
    ensure!(
        !provider
            .config()
            .state_dir
            .as_path()
            .join(source.lease_id.as_str())
            .exists(),
        "the released lease kept its directory"
    );

    let publication = match tokio::time::timeout(Duration::from_secs(30), published.next()).await {
        Ok(Some(event)) => event,
        result => {
            let status = NatsKvSnapshotCaptureStatusStore::new(async_nats::jetstream::new(client.clone())).await?;
            bail!(
                "protected publication failed: {result:?}; capture status: {:?}",
                status.get(&source.lease_id).await?
            );
        }
    };
    let event: SnapshotPublished = serde_json::from_slice(&publication.payload)?;
    assert_eq!(event.lease_id, source.lease_id);
    assert_eq!(event.artifact_type, ArtifactType::FirecrackerSnapshotV1);
    if real_scanner {
        let data = registry.data.lock().await;
        let reports: Vec<serde_json::Value> = data
            .blobs
            .values()
            .filter_map(|blob| serde_json::from_slice(blob).ok())
            .collect();
        ensure!(
            reports
                .iter()
                .any(|report| report["SchemaVersion"] == 2 && report["Metadata"]["OS"]["Family"] == "debian"),
            "publication must attach the scanner's Debian rootfs report; JSON blobs: {reports:?}"
        );
    } else {
        assert_eq!(std::fs::read(&scanned)?, b"package-database-seen");
    }

    let snapshot = OciArtifactRef {
        registry: registry.address.clone(),
        repository: policy().target_repository,
        digest: event.digest,
        artifact_type: event.artifact_type,
    };
    let requested = std::fs::read_to_string(&sign_request).context("the builder never asked for a signature")?;
    assert_eq!(
        requested.lines().collect::<Vec<_>>(),
        [
            "sign",
            "--key",
            KMS_URI,
            "--yes",
            "--tlog-upload=false",
            "--upload=true",
            "--allow-insecure-registry",
            &snapshot.allowlist_string(),
        ]
    );
    attach_cosign_signature(
        &*registry.client()?,
        &snapshot,
        &CosignSigner::from_private_key_pem(signing_key, None),
        std::slice::from_ref(&registry.address),
    )
    .await?;

    let mut restore_parts = crate::adapter::test_support::spec_parts("guest:release-test", 1, 60)?;
    restore_parts.image = SandboxImage::Snapshot {
        reference: snapshot,
        parent: None,
    };
    let restored = granted(
        broker
            .handle_lease_request(lease_request(restore_parts, "restored")?)
            .await,
        "restored lease",
    )?;
    assert_ne!(restored.lease_id, source.lease_id);
    let fork = granted(
        broker
            .handle_fork_request(LeaseForkRequest {
                tenant: request()?.tenant,
                source_lease_id: restored.lease_id.clone(),
                ttl_seconds: 60,
                idempotency_key: "fork-restored".into(),
            })
            .await,
        "fork restored lease",
    )?;
    assert_ne!(fork.lease_id, restored.lease_id);
    assert!(provider.holds_lease(&restored.lease_id).await);
    assert!(provider.holds_lease(&fork.lease_id).await);
    {
        let launches = launcher
            .launches
            .lock()
            .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        assert_eq!(
            launches.as_slice(),
            &[
                (expected_disk.clone(), false),
                (expected_disk.clone(), true),
                (expected_disk, true)
            ]
        );
    }
    let deleted = broker
        .handle_delete_lease(DeleteLeaseRequest {
            tenant: request()?.tenant,
            lease_id: fork.lease_id,
            operation_id: None,
        })
        .await;
    assert!(matches!(deleted, DeleteLeaseResponse::Deleted { .. }), "{deleted:?}");
    assert!(provider.holds_lease(&restored.lease_id).await);
    broker
        .handle_cancel(restored.lease_id, LeaseReleasedReason::Cancelled)
        .await?;
    provider.purge(&source.lease_id).await?;
    stop.cancel();
    worker.await??;
    Ok(())
}
