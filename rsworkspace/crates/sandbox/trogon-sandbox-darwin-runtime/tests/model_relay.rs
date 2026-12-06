use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use trogon_sandbox_contract::{CommandOutput, DARWIN_MODEL_RELAY_ENDPOINT, RunCommandResponse};
use trogon_sandbox_darwin_runtime::{DarwinLease, DarwinRuntime};
use trogon_std::env::{ReadEnv as _, SystemEnv};

#[tokio::test]
#[ignore = "needs a provisioned native Darwin image with curl and the current signed VM host: set TROGON_DARWIN_NATIVE_MANIFEST and use --ignored"]
async fn native_guest_reaches_only_the_opted_in_loopback_relay() -> Result<()> {
    let base = PathBuf::from(
        SystemEnv
            .var_os("TROGON_DARWIN_NATIVE_MANIFEST")
            .context("set TROGON_DARWIN_NATIVE_MANIFEST")?,
    );
    let mut manifest: Value = serde_json::from_reader(std::fs::File::open(&base)?)?;
    let parent = base.parent().context("manifest has no parent")?;
    for asset in ["host", "disk", "kernel", "initrd"] {
        let source = manifest[asset]["path"].as_str().context("asset has no path")?;
        manifest[asset]["path"] = json!(parent.join(source).canonicalize()?);
    }
    let relay = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    manifest["model_relay"] = json!({"tenant":"relay-proof","host_port":relay.local_addr()?.port()});
    manifest["shares"] = json!([]);
    let local = tempfile::tempdir()?;
    let path = local.path().join("relay.json");
    std::fs::write(&path, serde_json::to_vec(&manifest)?)?;
    let runtime = DarwinRuntime::from_manifest(&path, local.path()).await?;
    runtime.preflight().await?;
    let request = |id: &str, policy| {
        serde_json::from_value(json!({
            "lease_id":id,"request":{"tenant":"relay-proof","provider_pref":["darwin_vm"],"ttl_seconds":180,
                "idempotency_key":id,"persistent":false,"spec":{"image":{"kind":"registry","reference":manifest["image"]},
                    "workspace":{"empty":{}},"platform":{"guest":runtime.guest()},"cpu_seconds":45,
                    "memory_mib":manifest["max_memory_mib"],"network_policy":policy,"working_dir":"/tmp"}}
        }))
    };

    let port = DARWIN_MODEL_RELAY_ENDPOINT.port();
    let mut disabled = runtime.launch(&request("relay-disabled", json!("deny_all"))?).await?;
    let blocked = probe(&disabled, "relay-disabled", port).await;
    disabled.stop().await?;
    ensure!(
        matches!(blocked?.exit_code, 7 | 28),
        "DenyAll connected to the relay endpoint"
    );
    assert_no_connection(&relay).await?;

    let relay_policy = json!({"user_defined":{
        "rules":[],"deny_ranges":[], "allow_ranges":[DARWIN_MODEL_RELAY_ENDPOINT.to_string()],"opaque_tunnels":"allow"
    }});
    let mut enabled = runtime.launch(&request("relay-enabled", relay_policy)?).await?;
    let exchange = async {
        let wrong_port = probe(&enabled, "relay-enabled", port + 1).await?;
        ensure!(
            matches!(wrong_port.exit_code, 7 | 28),
            "alternate guest port was reachable"
        );
        assert_no_connection(&relay).await?;
        let (result, _) = tokio::try_join!(probe(&enabled, "relay-enabled", port), serve_fixture(&relay))?;
        ensure!(
            result.exit_code == 0 && result.stdout == b"fixture-body",
            "guest relay response differed: {result:?}"
        );
        assert_no_connection(&relay).await
    }
    .await;
    enabled.stop().await?;
    exchange
}

async fn probe(lease: &DarwinLease, name: &str, port: u16) -> Result<CommandOutput> {
    let url = format!("http://{}:{port}/fixture", DARWIN_MODEL_RELAY_ENDPOINT.ip());
    let request = serde_json::from_value(json!({"lease_id":name,"cwd":"/tmp","timeout_seconds":10,
        "command":["/usr/bin/curl","--disable","--noproxy","*","--ipv4","--max-time","3","--http1.0",
            "--silent","--show-error",url]}))?;
    match lease.control().exec(&request).await? {
        RunCommandResponse::Completed(result) if !result.timed_out.is_timed_out() => Ok(result),
        other => bail!("guest curl probe did not complete: {other:?}"),
    }
}

async fn serve_fixture(listener: &TcpListener) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(5), async {
        let (mut client, address) = listener.accept().await?;
        ensure!(address.ip() == Ipv4Addr::LOCALHOST, "relay connection was not loopback");
        let mut request = Vec::new();
        for _ in 0..4096 {
            request.push(client.read_u8().await?);
            if request.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        ensure!(request.starts_with(b"GET /fixture HTTP/1.0\r\n") && request.ends_with(b"\r\n\r\n"));
        client
            .write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 12\r\n\r\nfixture-body")
            .await?;
        client.shutdown().await?;
        Ok(())
    })
    .await?
}

async fn assert_no_connection(relay: &TcpListener) -> Result<()> {
    ensure!(
        tokio::time::timeout(Duration::from_millis(150), relay.accept())
            .await
            .is_err(),
        "unexpected host relay connection"
    );
    Ok(())
}
