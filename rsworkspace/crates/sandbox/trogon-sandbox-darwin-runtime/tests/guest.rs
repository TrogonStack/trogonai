use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::PathBuf;
use trogon_sandbox_contract::{CommandOutput, ReadFileResponse, RunCommandResponse, WriteFilesResponse};
use trogon_sandbox_darwin_runtime::{DarwinRuntime, GuestControl};
use trogon_std::env::{ReadEnv as _, SystemEnv};

async fn command(control: &GuestControl, argv: &[&str], timeout: u32) -> Result<CommandOutput> {
    let request = serde_json::from_value(json!({"lease_id":"runtime-proof","command":argv,"timeout_seconds":timeout}))?;
    match control.exec(&request).await? {
        RunCommandResponse::Completed(result) => Ok(result),
        _ => anyhow::bail!("guest command did not complete"),
    }
}

#[tokio::test]
#[ignore = "needs Apple silicon, a pinned entitled VM host and a provisioned ARM64 Darwin guest: set TROGON_DARWIN_MANIFEST and use --ignored"]
async fn operator_guest_round_trip() -> Result<()> {
    let path = PathBuf::from(
        SystemEnv
            .var_os("TROGON_DARWIN_MANIFEST")
            .context("set TROGON_DARWIN_MANIFEST")?,
    );
    let manifest: Value = serde_json::from_reader(std::fs::File::open(&path)?)?;
    let state = tempfile::tempdir()?;
    let runtime = DarwinRuntime::from_manifest(&path, state.path()).await?;
    runtime.recover().await?;
    let payload = serde_json::from_value(json!({
        "lease_id":"runtime-proof", "request":{"tenant":"sandbox-conformance","provider_pref":["darwin_vm"],
        "spec":{"image":{"kind":"registry","reference":manifest["image"]}, "workspace":{"empty":{}},
        "platform":{"guest":runtime.guest()}, "cpu_seconds":120,"memory_mib":manifest["max_memory_mib"],
        "network_policy":"deny_all","working_dir":"/tmp"}, "ttl_seconds":600, "idempotency_key":"runtime-proof",
        "persistent":false}
    }))?;
    let mut lease = runtime.launch(&payload).await?;
    let control = lease.control();
    let uname = command(control, &["/bin/sh", "-c", "uname -s -m"], 10).await?;
    ensure!(
        uname.exit_code == 0 && uname.stdout == b"Darwin arm64\n",
        "guest platform receipt mismatch"
    );
    let result = command(
        control,
        &["/bin/sh", "-c", "printf out; printf diagnostic >&2; exit 7"],
        10,
    )
    .await?;
    ensure!(
        result.exit_code == 7 && result.stdout == b"out" && result.stderr == b"diagnostic",
        "command outcome mismatch"
    );
    ensure!(
        command(control, &["/bin/sh", "-c", "exit 125"], 10).await?.exit_code == 125,
        "guest exit 125 lost"
    );
    let path = "/tmp/trogon-binary-proof";
    let write =
        serde_json::from_value(json!({"lease_id":"runtime-proof","files":[{"path":path,"content":[0,128,255]}]}))?;
    assert_eq!(control.write_files(&write).await?, WriteFilesResponse::Written);
    let read = serde_json::from_value(json!({"lease_id":"runtime-proof","path":path}))?;
    assert_eq!(
        control.read_file(&read).await?,
        ReadFileResponse::Content {
            data: vec![0, 128, 255]
        }
    );
    if runtime.supports_file_ops() {
        let request = serde_json::from_value(json!({"lease_id":"runtime-proof","op":{"op":"stat","path":path}}))?;
        ensure!(
            matches!(
                control.file_op(&request).await?,
                trogon_sandbox_contract::FileOpResponse::Stat { .. }
            ),
            "structured stat of the written file failed"
        );
    }
    let expired = command(control, &["/bin/sh", "-c", "sleep 5"], 1).await?;
    ensure!(expired.timed_out.is_timed_out(), "command deadline was not enforced");
    lease.stop().await?;
    let guests = state.path().join("darwin-guests");
    ensure!(
        std::fs::read_dir(&guests)?
            .collect::<std::io::Result<Vec<_>>>()?
            .iter()
            .all(|entry| entry.file_name() == "worker.lock" || entry.file_name() == "cold-snapshots")
            && std::fs::read_dir(guests.join("cold-snapshots"))?.next().is_none(),
        "guest state survived release"
    );
    Ok(())
}
