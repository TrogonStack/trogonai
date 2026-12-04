use std::path::PathBuf;
use trogon_std::env::{ReadEnv as _, SystemEnv};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use trogon_sandbox_contract::{GuestAccelerator, ProviderDispatchPayload, RunCommandResponse, WriteFilesResponse};
use trogon_sandbox_darwin_runtime::DarwinRuntime;

#[tokio::test]
#[ignore = "needs Apple silicon, a Metal-enabled guest and a matrix workload and library: set TROGON_DARWIN_MANIFEST, TROGON_DARWIN_METAL_PROGRAM and TROGON_DARWIN_METAL_LIBRARY and use --ignored"]
async fn operator_guest_metal_known_answer() -> Result<()> {
    let env_path = |name: &str| {
        SystemEnv
            .var_os(name)
            .map(PathBuf::from)
            .with_context(|| format!("missing {name}"))
    };
    let path = env_path("TROGON_DARWIN_MANIFEST")?;
    let manifest: Value = serde_json::from_reader(std::fs::File::open(&path)?)?;
    let program = std::fs::read(env_path("TROGON_DARWIN_METAL_PROGRAM")?)?;
    let library = std::fs::read(env_path("TROGON_DARWIN_METAL_LIBRARY")?)?;
    let state = tempfile::tempdir()?;
    let runtime = DarwinRuntime::from_manifest(&path, state.path()).await?;
    runtime.preflight().await?;
    let guest = runtime.guest();
    ensure!(
        guest.accelerator == Some(GuestAccelerator::Metal),
        "fixture must enable native Metal"
    );
    let id = "native-metal-proof";
    let request: ProviderDispatchPayload = serde_json::from_value(json!({
        "lease_id":id,"target":{"worker_id":"apple-proof","attempt_id":id,"epoch":1},
        "request":{"tenant":"sandbox-conformance","provider_pref":["darwin_vm"],"ttl_seconds":600,"idempotency_key":id,
            "persistent":false,"spec":{"image":{"kind":"registry","reference":manifest["image"]},
                "workspace":{"empty":{}},"platform":{"guest":guest},
                "cpu_seconds":120,"memory_mib":manifest["max_memory_mib"],"network_policy":"deny_all","working_dir":"/tmp"}}
    }))?;
    let mut lease = runtime.launch(&request).await?;
    let computation: Result<String> = async {
        let files = serde_json::from_value(json!({"lease_id":id,"files":[
            {"path":"/tmp/matrix-proof","content":program},
            {"path":"/tmp/matrix.metallib","content":library}
        ]}))?;
        ensure!(lease.control().write_files(&files).await? == WriteFilesResponse::Written);
        let run = serde_json::from_value(json!({"lease_id":id,"cwd":"/tmp","command":["/bin/sh","-ec",
            "chmod 700 /tmp/matrix-proof && exec /tmp/matrix-proof /tmp/matrix.metallib"],"timeout_seconds":30}))?;
        let RunCommandResponse::Completed(output) = lease.control().exec(&run).await? else {
            anyhow::bail!("guest compute command did not complete");
        };
        ensure!(
            output.exit_code == 0,
            "guest compute exited with {}: stdout={} stderr={}",
            output.exit_code,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = std::str::from_utf8(&output.stdout)?;
        let matrix = stdout
            .lines()
            .find(|line| line.starts_with("matmul 64x64: PASS"))
            .context("missing known-answer result")?;
        ensure!(
            matrix.contains("max_err=0.000000"),
            "matrix result differs from CPU reference"
        );
        Ok(matrix.to_owned())
    }
    .await;
    let stopped = lease.stop().await;
    let recovered = runtime.recover().await;
    stopped?;
    recovered?;
    let matrix = computation?;
    report_known_answer(&matrix);
    Ok(())
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        debug_remnants,
        reason = "This operator test emits its verified known-answer result as acceptance output."
    )
)]
fn report_known_answer(matrix: &str) {
    println!("{matrix}");
}
