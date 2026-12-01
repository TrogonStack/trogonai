use trogon_std::env::{ReadEnv as _, SystemEnv};
#[path = "host_mount_fixture.rs"]
mod host_mount_fixture;
#[path = "worker_fixture.rs"]
mod worker_fixture;
pub use worker_fixture::WorkerFixture;

use anyhow::{Context, Result, ensure};
use async_nats::Client;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::StreamExt;
use serde_json::{Value, json};
use std::{net::TcpListener, path::Path, time::Duration};
use tokio::process::Command;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{OciImageRef, ProviderKind, TenantId, WorkerHeartbeat};
use trogon_sandbox_dev::{
    DevError, generate_api_key, register_api_key, wait_for_authenticated_broker, wait_for_broker, wait_for_tcp,
};
use trogon_sandbox_protocol::tenant_kv_key;

pub async fn run(
    probe: &Path,
    server: &JetStreamTestServer,
    client: &Client,
    tenant: &TenantId,
    manifest: &Value,
    signing_seed: &[u8; 32],
    fixture: WorkerFixture<'_>,
) -> Result<()> {
    let WorkerFixture {
        worker,
        terminal_trust_file,
    } = fixture;
    let worker_bin_dir = Path::new(env!("CARGO_BIN_EXE_trogon-sandbox-darwin-worker"))
        .parent()
        .context("missing binary directory")?;
    let bin_dir = SystemEnv
        .var_os("TROGON_SANDBOX_TEST_BIN_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| worker_bin_dir.to_owned());
    let nats = format!("nats://{}", server.address());
    let addr = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?;
    let api_key = generate_api_key()?;
    register_api_key(&nats, tenant, &api_key).await?;
    let mut broker = Command::new(bin_dir.join("trogon-sandbox-broker"));
    match (
        SystemEnv.var_os("TROGON_SANDBOX_TEST_SPICEDB_ENDPOINT"),
        SystemEnv.var_os("TROGON_SANDBOX_TEST_SPICEDB_TOKEN"),
    ) {
        (Some(endpoint), Some(token)) => {
            broker
                .env("SANDBOX_AUTHZ_ENFORCE", "true")
                .env("SPICEDB_ENDPOINT", endpoint)
                .env("SPICEDB_TOKEN", token)
                .env("SANDBOX_SPICEDB_TENANT_RESOURCE_TYPE", "sandbox_tenant");
        }
        (None, None) => {
            broker.env("SANDBOX_AUTHZ_ENFORCE", "false");
        }
        _ => anyhow::bail!("the SpiceDB test fixture requires both an endpoint and a token"),
    }
    broker
        .kill_on_drop(true)
        .env("NATS_URL", &nats)
        .env("SANDBOX_INSECURE_DEV", "false")
        .env("SANDBOX_ENFORCE_IMAGE_ALLOWLIST", "true")
        .env("SANDBOX_TERMINAL_TRUST_FILE", terminal_trust_file)
        .env("SANDBOX_ALLOW_NO_TTL_LEASES", "true")
        .env("SANDBOX_ENFORCE_WORKER_REGISTRY", "true")
        .env("SANDBOX_METRICS_ADDR", "127.0.0.1:0")
        .env("SANDBOX_QUOTA_BACKEND", "nats-kv")
        .env("SANDBOX_IDEMPOTENCY_BACKEND", "nats-kv")
        .env("SANDBOX_JETSTREAM_REPLICAS", "1")
        .env("SANDBOX_DISPATCH_SIGNING_KEY_ID", "worker-test")
        .env("SANDBOX_DISPATCH_SIGNING_KEY", STANDARD.encode(signing_seed));
    let mut broker = broker
        .spawn()
        .context("build trogon-sandbox-broker before the public SDK acceptance test")?;
    wait_for_authenticated_broker(&nats, tenant, Duration::from_secs(60), &api_key).await?;
    if SystemEnv.var_os("TROGON_SANDBOX_TEST_SPICEDB_ENDPOINT").is_some() {
        ensure!(
            matches!(
                wait_for_broker(&nats, tenant, Duration::from_secs(5)).await,
                Err(DevError::BrokerRefused)
            ),
            "the authorization fixture must refuse an anonymous tenant request"
        );
        let ungranted_tenant = TenantId::new("transport-ungranted")?;
        let ungranted_key = generate_api_key()?;
        register_api_key(&nats, &ungranted_tenant, &ungranted_key).await?;
        ensure!(
            matches!(
                wait_for_authenticated_broker(&nats, &ungranted_tenant, Duration::from_secs(5), &ungranted_key).await,
                Err(DevError::BrokerRefused)
            ),
            "the authorization fixture must refuse a valid principal without a tenant grant"
        );
    }
    let image: OciImageRef = serde_json::from_value(manifest["image"].clone())?;
    let bucket = async_nats::jetstream::new(client.clone())
        .get_key_value("sandbox-image-allowlist")
        .await?;
    bucket
        .put(
            tenant_kv_key(tenant),
            serde_json::to_vec(&json!({"patterns":[image.allowlist_string()]}))?.into(),
        )
        .await?;
    host_mount_fixture::seed(client, tenant, manifest).await?;
    let mut gateway = Command::new(bin_dir.join("trogon-sandbox-ws-gateway"));
    if manifest["application_preview"] == true {
        let mut key = [0_u8; 32];
        getrandom::fill(&mut key)?;
        let key_spec: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
        gateway
            .env("SANDBOX_PREVIEW_SIGNING_KEYS", format!("test={key_spec}"))
            .env("SANDBOX_PREVIEW_PUBLIC_URL", format!("http://{addr}"))
            .env("SANDBOX_PREVIEW_TTL_SECONDS", "8");
    }
    let mut gateway = gateway
        .kill_on_drop(true)
        .env("SANDBOX_METRICS_ADDR", "127.0.0.1:0")
        .arg("--listen")
        .arg(addr.to_string())
        .arg("--nats-url")
        .arg(&nats)
        .spawn()
        .context("build trogon-sandbox-ws-gateway before the public SDK acceptance test")?;
    wait_for_tcp(
        "gateway",
        &addr.to_string(),
        Duration::from_secs(30),
        "public SDK acceptance",
    )
    .await?;
    let mount_fixture =
        SystemEnv.var_os("TROGON_SANDBOX_TEST_HOST_MOUNTS").as_deref() == Some(std::ffi::OsStr::new("1"));
    let heartbeat_subject = if mount_fixture {
        trogon_sandbox_protocol::subjects::worker_heartbeat(ProviderKind::DarwinVm, worker)
    } else {
        "sandbox.worker.heartbeat.>".to_owned()
    };
    let mut beats = client.subscribe(heartbeat_subject).await?;
    client.flush().await?;
    let ready_heartbeat = tokio::time::timeout(Duration::from_secs(20), beats.next())
        .await?
        .context("worker stopped heartbeating")?;
    if mount_fixture {
        let heartbeat: WorkerHeartbeat = serde_json::from_slice(&ready_heartbeat.payload)?;
        ensure!(
            &heartbeat.worker_id == worker
                && heartbeat.capacity.current_leases == 0
                && heartbeat.capacity.max_concurrent_leases > 0,
            "mount escalation negative control requires an exact fresh free-worker heartbeat"
        );
        host_mount_fixture::capture_ready(&heartbeat)?;
    }
    let mut run = Command::new("node");
    if mount_fixture {
        run.env("TROGON_SANDBOX_TEST_MOUNT_FREE_SLOT_CONFIRMED", "1");
    }
    let startup_seconds = manifest["startup_seconds"]
        .as_u64()
        .context("missing guest startup budget")?;
    run.kill_on_drop(true)
        .arg(probe)
        .env("SANDBOX_NATS_URL", &nats)
        .env(
            "SANDBOX_MCP_BINARY",
            SystemEnv
                .var_os("SANDBOX_MCP_BINARY")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| bin_dir.join("trogon-sandbox-mcp")),
        )
        .env("SANDBOX_DARWIN_MAX_MEMORY_MIB", manifest["max_memory_mib"].to_string())
        .env("SANDBOX_GATEWAY_HTTP_URL", format!("http://{addr}"))
        .env("SANDBOX_GATEWAY_WS_URL", format!("ws://{addr}"))
        .env("SANDBOX_TENANT", tenant.as_str())
        .env("SANDBOX_API_KEY", api_key.expose_secret())
        .env("SANDBOX_DARWIN_IMAGE", serde_json::to_string(&image)?)
        .env("SANDBOX_DARWIN_STARTUP_SECONDS", startup_seconds.to_string())
        .env(
            "SANDBOX_DARWIN_COLD_SNAPSHOTS",
            manifest["cold_disk_snapshots"].is_object().to_string(),
        )
        .env(
            "SANDBOX_DARWIN_FILE_OPS",
            manifest["structured_file_ops"].as_bool().unwrap_or(false).to_string(),
        )
        .env("SANDBOX_DARWIN_MODE", "native");
    let status = tokio::time::timeout(Duration::from_secs(3 * startup_seconds + 180), run.status()).await??;
    gateway.kill().await?;
    broker.kill().await?;
    ensure!(status.success(), "public SDK and CLI acceptance failed");
    Ok(())
}

pub async fn capture_fixture_custody(server: &JetStreamTestServer) -> Result<()> {
    host_mount_fixture::capture_custody(server).await
}
