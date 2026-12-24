#![cfg(any(target_os = "linux", target_os = "macos"))]

use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};
use trogon_sandbox_contract::{Digest, ProviderDispatchPayload};
use trogon_sandbox_darwin_runtime::{CpuStop, DarwinRuntime, digest_boot_file};
use trogon_std::env::{ReadEnv as _, SystemEnv};

#[tokio::test]
#[ignore = "requires TROGON_DARWIN_MANIFEST with a real Wasmtime Darwin guest"]
async fn operator_guest_wasm_enforces_memory_and_startup_cpu_limits() -> Result<()> {
    let manifest = std::path::PathBuf::from(
        SystemEnv
            .var_os("TROGON_DARWIN_MANIFEST")
            .context("missing TROGON_DARWIN_MANIFEST")?,
    );
    let state = tempfile::tempdir()?;
    let runtime = DarwinRuntime::from_manifest(&manifest, state.path()).await?;
    runtime.preflight().await?;
    ensure!(
        runtime.enforces_cpu_time_limit(),
        "expected a CPU-supervised Wasmtime host"
    );
    let memory = runtime.boot_profile().max_memory_mib.get();
    let request = |id: &str, memory_mib: u32| -> Result<ProviderDispatchPayload> {
        Ok(serde_json::from_value(json!({
            "lease_id":id,"target":{"worker_id":"resource-proof","attempt_id":id,"epoch":1},
            "request":{"tenant":"resource-proof","provider_pref":["darwin_vm"],"persistent":false,
                "ttl_seconds":600,"idempotency_key":id,"spec":{
                    "image":{"kind":"registry","reference":runtime.image()},"workspace":{"empty":{}},
                    "platform":{"guest":runtime.guest()},"working_dir":"/tmp","network_policy":"deny_all",
                    "cpu_seconds":1,"memory_mib":memory_mib
                }}
        }))?)
    };
    let denied = runtime
        .launch(&request("excess-memory", memory + 1)?)
        .await
        .err()
        .context("accepted excess memory")?;
    ensure!(
        denied.to_string() == "unsupported memory or disk quota",
        "wrong memory refusal"
    );
    let before = child_cpu()?;
    let limited = request("short-cpu", memory)?;
    let stopped = tokio::time::timeout(Duration::from_secs(40), runtime.launch(&limited))
        .await?
        .err()
        .context("guest became ready within one CPU second")?;
    ensure!(stopped.downcast_ref::<CpuStop>() == Some(&CpuStop::Exhausted));
    ensure!(child_cpu()?.saturating_sub(before) >= Duration::from_secs(1));
    for entry in fs::read_dir(state.path().join("darwin-guests"))? {
        ensure!(
            !entry?.file_name().to_string_lossy().starts_with("guest-"),
            "startup left guest state"
        );
    }
    Ok(())
}

#[tokio::test]
async fn wasm_startup_cpu_exhaustion_preempts_readiness_and_reaps_the_owned_host() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let host = root.join("host");
    fs::write(
        &host,
        r#"#!/bin/sh
if [ "$1" = "--doctor" ]; then
  printf '%s\n' '{"available":true,"backend":"wasmtime","guest_arch":"arm64","live_mount":false,"cold_disk_snapshot":false}'
  exit 0
fi
printf '%s\n' "$$" > "$(dirname "$0")/host.pid"
while :; do :; done
"#,
    )?;
    fs::set_permissions(&host, fs::Permissions::from_mode(0o700))?;
    for name in ["kernel", "initrd", "module"] {
        fs::write(root.join(name), name)?;
    }
    fs::write(
        root.join("disk"),
        serde_json::to_vec(&json!({"totalBytes":4 * (1 << 20)}))?,
    )?;
    let artifact = |name: &str| -> Result<serde_json::Value> {
        Ok(json!({"path":name,"digest":digest_boot_file(&root.join(name))?}))
    };
    let image = json!({"registry":"","repository":"synthetic","digest":Digest::from_sha256([1;32])});
    let manifest = root.join("manifest.json");
    fs::write(
        &manifest,
        serde_json::to_vec(&json!({
            "image":image,"host":artifact("host")?,"kernel":artifact("kernel")?,"initrd":artifact("initrd")?,
            "disk":artifact("disk")?,"module":artifact("module")?,"packed_disk_digest":Digest::from_sha256([2;32]),
            "boot_args":"","max_memory_mib":64,"max_cpus":1,"startup_seconds":30
        }))?,
    )?;
    let runtime = DarwinRuntime::from_manifest(&manifest, root).await?;
    runtime.preflight().await?;
    let payload: ProviderDispatchPayload = serde_json::from_value(json!({
        "lease_id":"startup-cpu","request":{"tenant":"startup-cpu","provider_pref":["darwin_vm"],"persistent":false,
        "ttl_seconds":60,"idempotency_key":"startup-cpu","spec":{
            "image":{"kind":"registry","reference":image},"workspace":{"empty":{}},"env":{},
            "platform":{"guest":runtime.guest()},"cpu_seconds":1,"memory_mib":64,"disk_mib":4,"network_policy":"deny_all"
        }}
    }))?;
    let initial_cpu = child_cpu()?;
    let start = Instant::now();
    let outcome = tokio::time::timeout(Duration::from_secs(40), runtime.launch(&payload)).await?;
    let elapsed = start.elapsed();
    let consumed = child_cpu()?
        .checked_sub(initial_cpu)
        .context("child CPU accounting decreased")?;
    let pid: libc::pid_t = fs::read_to_string(root.join("host.pid"))?.trim().parse()?;
    ensure!(unsafe { libc::kill(pid, 0) } == -1, "owned startup host was not reaped");
    ensure!(
        std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH),
        "startup PID is still present"
    );
    let mut entries = fs::read_dir(root.join("darwin-guests"))?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort();
    ensure!(
        entries
            == vec![
                std::ffi::OsString::from("cold-snapshots"),
                std::ffi::OsString::from("worker.lock")
            ],
        "failed startup left lease state behind"
    );
    ensure!(
        fs::read_dir(root.join("darwin-guests/cold-snapshots"))?
            .next()
            .is_none(),
        "failed startup left snapshot state behind"
    );
    eprintln!("owned startup child CPU={consumed:?}, wall={elapsed:?}; PID reaped and state inspected");
    ensure!(
        consumed >= Duration::from_secs(1),
        "synthetic host did not consume the requested CPU budget; result is uncalibrated"
    );
    let error = outcome.err().context("busy unready host became ready")?;
    ensure!(
        error.downcast_ref::<CpuStop>() == Some(&CpuStop::Exhausted),
        "startup did not preserve typed CPU exhaustion: {error:#}"
    );
    ensure!(
        elapsed < Duration::from_secs(30),
        "CPU stop waited for readiness timeout"
    );
    Ok(())
}

fn child_cpu() -> Result<Duration> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    ensure!(
        unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, usage.as_mut_ptr()) } == 0,
        "independent child CPU oracle unavailable"
    );
    let usage = unsafe { usage.assume_init() };
    let time = |value: libc::timeval| -> Result<Duration> {
        Ok(Duration::from_secs(value.tv_sec.try_into()?) + Duration::from_micros(value.tv_usec.try_into()?))
    };
    Ok(time(usage.ru_utime)? + time(usage.ru_stime)?)
}
