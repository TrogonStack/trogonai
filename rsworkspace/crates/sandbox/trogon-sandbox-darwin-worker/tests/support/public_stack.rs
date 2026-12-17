use trogon_std::env::{ReadEnv as _, SystemEnv};
#[path = "host_mount_fixture.rs"]
mod host_mount_fixture;
#[path = "managed_workspace.rs"]
mod managed_workspace;
#[path = "nats_role_fixture.rs"]
pub mod nats_role_fixture;
#[path = "public_stack_auth.rs"]
mod public_stack_auth;
#[path = "worker_fixture.rs"]
mod worker_fixture;
pub use public_stack_auth::preflight_only as auth_preflight_only;
pub use worker_fixture::{Lifecycle, WorkerFixture};

use anyhow::{Context, Result, ensure};
use async_nats::Client;
use futures::StreamExt;
use serde_json::{Value, json};
use std::{net::TcpListener, path::Path, time::Duration};
use tokio::process::Command;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{OciImageRef, ProviderKind, TenantId, WorkerHeartbeat};
use trogon_sandbox_dev::wait_for_tcp;
use trogon_sandbox_protocol::tenant_kv_key;

pub async fn run(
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
        lifecycle,
        probe,
        managed_slots,
    } = fixture;
    let worker_bin_dir = Path::new(env!("CARGO_BIN_EXE_trogon-sandbox-darwin-worker"))
        .parent()
        .context("missing binary directory")?;
    let bin_dir = SystemEnv
        .var_os("TROGON_SANDBOX_TEST_BIN_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| worker_bin_dir.to_owned());
    let nats = nats_role_fixture::url(server.address(), nats_role_fixture::Role::Bootstrap)?;
    let addr = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?;
    let (mut broker, api_key) = public_stack_auth::start(
        server.address(),
        client,
        tenant,
        signing_seed,
        terminal_trust_file,
        &bin_dir,
    )
    .await?;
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
    let stdio_cli = SystemEnv
        .var_os("TROGON_SANDBOX_TEST_MANAGED_WORKSPACE_STDIO_CLI")
        .map(std::path::PathBuf::from);
    let needs_gateway = probe.is_some() || (managed_slots.is_some() && stdio_cli.is_some());
    let mut gateway = if needs_gateway {
        Some(start_gateway(&bin_dir, &addr.to_string(), server.address(), manifest).await?)
    } else {
        None
    };
    if let Some(config) = managed_slots {
        let sdk = trogon_sandbox_client::SandboxClient::from_client(client.clone())
            .with_api_key(api_key.expose_secret().to_owned());
        managed_workspace::Fixture {
            client,
            sdk: &sdk,
            tenant,
            worker,
            manifest,
            config,
            nats: nats.as_str(),
            bin_dir: &bin_dir,
            stdio_cli: stdio_cli.as_deref().map(|module| managed_workspace::Cli {
                module,
                gateway: addr,
                api_key: api_key.expose_secret(),
            }),
        }
        .run()
        .await?;
    }
    let Some(probe) = probe else {
        if let Some(gateway) = &mut gateway {
            gateway.kill().await?;
        }
        broker.kill().await?;
        return Ok(());
    };
    let mount_fixture =
        SystemEnv.var_os("TROGON_SANDBOX_TEST_HOST_MOUNTS").as_deref() == Some(std::ffi::OsStr::new("1"));
    let heartbeat_subject = trogon_sandbox_protocol::subjects::worker_heartbeat(ProviderKind::DarwinVm, worker);
    let mut beats = client.subscribe(heartbeat_subject).await?;
    trogon_nats::test_support::confirm_subscribed(client).await?;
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
    nats_role_fixture::isolate(&mut run)?;
    if !nats_role_fixture::enabled()? {
        run.env("SANDBOX_NATS_URL", nats.as_str());
    }
    if mount_fixture {
        run.env("TROGON_SANDBOX_TEST_MOUNT_FREE_SLOT_CONFIRMED", "1");
    }
    let startup_seconds = manifest["startup_seconds"]
        .as_u64()
        .context("missing guest startup budget")?;
    run.kill_on_drop(true)
        .arg(probe)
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
        .env("SANDBOX_DARWIN_MODE", super::wasm_fixture::mode(manifest));
    if let Some(lifecycle) = &lifecycle {
        lifecycle.prepare()?;
    }
    let mut node = run.spawn()?;
    let completion = async {
        match lifecycle {
            Some(lifecycle) => lifecycle.supervise(&mut node, client, worker).await,
            None => Ok(node.wait().await?),
        }
    };
    let status = tokio::time::timeout(Duration::from_secs(3 * startup_seconds + 180), completion).await??;
    gateway.context("missing public SDK test gateway")?.kill().await?;
    broker.kill().await?;
    ensure!(status.success(), "public SDK and CLI acceptance failed");
    Ok(())
}

async fn start_gateway(
    bin_dir: &Path,
    listen: &str,
    nats_address: &str,
    manifest: &Value,
) -> Result<tokio::process::Child> {
    let mut gateway = Command::new(bin_dir.join("trogon-sandbox-ws-gateway"));
    nats_role_fixture::isolate(&mut gateway)?;
    if nats_role_fixture::enabled()? {
        gateway.env(
            "NATS_URL",
            nats_role_fixture::url(nats_address, nats_role_fixture::Role::Gateway)?.as_str(),
        );
    } else {
        gateway.arg("--nats-url").arg(format!("nats://{nats_address}"));
    }
    if manifest["application_preview"] == true {
        let mut key = [0_u8; 32];
        getrandom::fill(&mut key)?;
        let key_spec: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
        gateway
            .env("SANDBOX_PREVIEW_SIGNING_KEYS", format!("test={key_spec}"))
            .env("SANDBOX_PREVIEW_PUBLIC_URL", format!("http://{listen}"))
            .env("SANDBOX_PREVIEW_TTL_SECONDS", "8");
    }
    let gateway = gateway
        .kill_on_drop(true)
        .env("SANDBOX_METRICS_ADDR", "127.0.0.1:0")
        .arg("--listen")
        .arg(listen)
        .spawn()
        .context("build trogon-sandbox-ws-gateway before the public SDK acceptance test")?;
    wait_for_tcp("gateway", listen, Duration::from_secs(30), "public SDK acceptance").await?;
    Ok(gateway)
}

pub async fn capture_fixture_custody(server: &JetStreamTestServer) -> Result<()> {
    if let Some(ownership) = server.configured_ownership().await? {
        host_mount_fixture::publish_custody(
            "nats-custody.json",
            &json!({
                "schema":"native-role-nats-custody-v1", "harness_pid":std::process::id(),
                "configured_fixture_ownership":ownership
            }),
        )
    } else {
        host_mount_fixture::capture_custody(server).await
    }
}

pub async fn qualify_fixture(server: &JetStreamTestServer) -> Result<()> {
    if let Some(receipt) = nats_role_fixture::preflight(server).await? {
        host_mount_fixture::publish_custody("nats-role-preflight.json", &receipt)?;
    }
    Ok(())
}
