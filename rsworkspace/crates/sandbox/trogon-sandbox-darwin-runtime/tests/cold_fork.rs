use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use trogon_sandbox_actor_agent::ControlDisk;
use trogon_std::env::{ReadEnv as _, SystemEnv};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use trogon_sandbox_contract::{
    GuestExecutionMode, KillCommandResponse, PollCommandResponse, ProviderDispatchPayload, ReadFileResponse,
    RunCommandRequest, RunCommandResponse, TenantId, WorkerId, WriteFilesResponse,
};
use trogon_sandbox_darwin_runtime::{DarwinLease, DarwinRuntime};

#[tokio::test]
#[ignore = "needs a preflighted Darwin host and a flush-capable guest with cold_disk_snapshots: set TROGON_DARWIN_MANIFEST and use --ignored"]
async fn operator_guest_cold_fork() -> Result<()> {
    let path = PathBuf::from(
        SystemEnv
            .var_os("TROGON_DARWIN_MANIFEST")
            .context("missing TROGON_DARWIN_MANIFEST")?,
    );
    let manifest: Value = serde_json::from_reader(std::fs::File::open(&path)?)?;
    let state = tempfile::tempdir()?;
    let runtime = DarwinRuntime::from_manifest(&path, state.path()).await?;
    runtime.preflight().await?;
    ensure!(
        runtime.supports_cold_snapshots(),
        "manifest must enable native cold disk snapshots"
    );
    let shell = GuestShell::from_mode(runtime.guest().execution_mode);
    let marker = format!("{}/cold-fork-marker", shell.marker_directory());
    let dispatch = |lease: &str, tenant: &str, image: Value| -> Result<ProviderDispatchPayload> {
        Ok(serde_json::from_value(json!({
            "lease_id":lease,
            "target":{"worker_id":"apple-proof","attempt_id":lease,"epoch":1},
            "request":{"tenant":tenant,"provider_pref":["darwin_vm"],"ttl_seconds":600,"idempotency_key":lease,"persistent":false,
                "spec":{"image":image,"workspace":{"empty":{}},"platform":{"guest":runtime.guest()},
                    "cpu_seconds":120,"memory_mib":manifest["max_memory_mib"],"network_policy":"deny_all","working_dir":"/tmp"}}
        }))?)
    };
    let owner = "sandbox-conformance";
    let original = dispatch(
        "parent",
        owner,
        json!({"kind":"registry","reference":manifest["image"]}),
    )?;
    println!("Cold proof phase: parent_launch");
    let mut parent = runtime.launch(&original).await?;
    println!("Cold proof phase: parent_started");
    install_boot_probe(&parent, "parent")
        .await
        .context("parent boot probe installation failed")?;
    println!("Cold proof phase: boot_probe_installed");
    let parent_boot = private_probe(&parent, "parent", BOOT_PROBE_PATH)
        .await
        .context("parent native boot identity probe failed")?;
    println!("Cold proof phase: parent_boot_identity_read");
    let parent_random = private_probe(&parent, "parent", &shell.random_sample_script())
        .await
        .context("parent random sample read failed")?;
    println!("Cold proof phase: parent_random_sample_read");
    ensure!(parent_random.len() == 64, "parent random sample length mismatch");
    ensure!(
        control_records(state.path())?.len() == 1,
        "expected one owned control record"
    );
    command(&parent, "parent", &format!("echo captured > {marker}")).await?;

    refuse_snapshot_while_busy(&mut parent, "parent", shell).await?;

    println!("Cold proof phase: capture_started");
    let receipt = parent.snapshot("checkpoint").await?;
    println!("Cold proof phase: capture_complete");
    ensure!(
        parent.snapshot("checkpoint").await? == receipt,
        "capture retry changed receipt"
    );
    if manifest["cold_disk_snapshots"]["max_snapshots_per_tenant"] == 1 {
        ensure!(
            parent.snapshot("over-quota").await.is_err(),
            "accepted a second retained snapshot"
        );
    }
    let image = json!({"kind":"native_snapshot","reference":receipt.reference});
    let foreign = dispatch("foreign", "other-tenant", image.clone())?;
    ensure!(
        runtime.launch(&foreign).await.is_err(),
        "foreign snapshot restore succeeded"
    );
    command(&parent, "parent", &format!("echo parent > {marker}")).await?;

    println!("Cold proof phase: child_launch");
    let mut child = runtime.launch(&dispatch("child", owner, image.clone())?).await?;
    println!("Cold proof phase: child_started");
    let child_boot = private_probe(&child, "child", BOOT_PROBE_PATH)
        .await
        .context("child native boot identity probe failed")?;
    println!("Cold proof phase: child_boot_identity_read");
    let child_random = private_probe(&child, "child", &shell.random_sample_script())
        .await
        .context("child random sample read failed")?;
    println!("Cold proof phase: child_random_sample_read");
    ensure!(
        !parent_boot.is_empty() && !child_boot.is_empty() && parent_boot != child_boot,
        "cold restore did not report a fresh kernel boot identity"
    );
    ensure!(
        child_random.len() == 64 && parent_random != child_random,
        "cold boot entropy sample was reused"
    );
    println!("Cold proof phase: credential_comparison");
    verify_distinct_credentials(state.path())?;
    println!("Cold freshness proof passed independent kernel boots, random samples and per-lease mTLS credentials.");
    ensure!(command(&child, "child", &shell.read_file_script(&marker)).await? == b"captured\n");
    command(&child, "child", &format!("echo child > {marker}")).await?;
    ensure!(command(&parent, "parent", &shell.read_file_script(&marker)).await? == b"parent\n");
    let worker = WorkerId::new("apple-proof")?;
    ensure!(
        !runtime
            .delete_snapshot(&TenantId::new("other-tenant")?, &receipt.reference, &worker)
            .await?
    );
    ensure!(
        runtime
            .delete_snapshot(&TenantId::new(owner)?, &receipt.reference, &worker)
            .await?
    );
    ensure!(
        runtime
            .launch(&dispatch("deleted", owner, image.clone())?)
            .await
            .is_err()
    );
    let replacement = parent.snapshot("checkpoint").await?;
    ensure!(replacement.reference.id != receipt.reference.id);
    ensure!(runtime.launch(&dispatch("stale", owner, image)?).await.is_err());
    ensure!(
        !runtime
            .delete_snapshot(&TenantId::new(owner)?, &receipt.reference, &worker)
            .await?
    );
    ensure!(
        runtime
            .delete_snapshot(&TenantId::new(owner)?, &replacement.reference, &worker)
            .await?
    );
    ensure!(command(&child, "child", &shell.read_file_script(&marker)).await? == b"child\n");
    child.stop().await?;
    parent.stop().await?;
    runtime.recover().await?;
    println!("Cold proof phase: cleanup_complete");
    Ok(())
}

#[tokio::test]
#[ignore = "needs a Darwin host and a count-one cold snapshot manifest with retention 30s: set TROGON_DARWIN_RETENTION_MANIFEST; run cargo test -p trogon-sandbox-darwin-runtime --test cold_fork operator_guest_cold_snapshot_retention -- --ignored --exact"]
async fn operator_guest_cold_snapshot_retention() -> Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(240), retention_round_trip())
        .await
        .context("cold retention acceptance exceeded its own deadline")?
}

async fn retention_round_trip() -> Result<()> {
    let path = PathBuf::from(
        SystemEnv
            .var_os("TROGON_DARWIN_RETENTION_MANIFEST")
            .context("missing TROGON_DARWIN_RETENTION_MANIFEST")?,
    );
    let manifest: Value = serde_json::from_reader(std::fs::File::open(&path)?)?;
    let retention = manifest["cold_disk_snapshots"]["retention_seconds"]
        .as_u64()
        .context("retention fixture requires an expiry policy")?;
    ensure!(
        retention == 30,
        "retention fixture requires thirty seconds for capture and child startup"
    );
    ensure!(
        manifest["cold_disk_snapshots"]["max_snapshots_per_tenant"] == 1,
        "retention fixture requires count-one snapshot quota"
    );
    let state = tempfile::tempdir()?;
    let runtime = DarwinRuntime::from_manifest(&path, state.path()).await?;
    let shell = GuestShell::from_mode(runtime.guest().execution_mode);
    let marker = format!("{}/retention-marker", shell.marker_directory());
    let dispatch = |lease: &str, image: Value| -> Result<ProviderDispatchPayload> {
        Ok(serde_json::from_value(json!({
            "lease_id":lease,"target":{"worker_id":"retention-proof","attempt_id":lease,"epoch":1},
            "request":{"tenant":"retention-owner","provider_pref":["darwin_vm"],"ttl_seconds":600,
                "idempotency_key":lease,"persistent":false,
                "spec":{"image":image,"workspace":{"empty":{}},"platform":{"guest":runtime.guest()},
                    "cpu_seconds":120,"memory_mib":manifest["max_memory_mib"],"network_policy":"deny_all","working_dir":"/tmp"}}
        }))?)
    };
    let mut parent = runtime
        .launch(&dispatch(
            "retention-parent",
            json!({"kind":"registry","reference":manifest["image"]}),
        )?)
        .await?;
    command(&parent, "retention-parent", &format!("echo retained > {marker}")).await?;
    let receipt = parent.snapshot("expiry").await?;
    ensure!(
        receipt.reference.expires_at.is_some(),
        "capture did not report retention expiry"
    );
    ensure!(
        parent.snapshot("over-quota").await.is_err(),
        "count-one quota admitted a second capture before expiry"
    );
    let image = json!({"kind":"native_snapshot","reference":receipt.reference});
    let mut child = runtime.launch(&dispatch("retention-child", image.clone())?).await?;
    ensure!(command(&child, "retention-child", &shell.read_file_script(&marker)).await? == b"retained\n");
    tokio::time::sleep(std::time::Duration::from_secs(retention + 1)).await;
    runtime.expire_snapshots().await?;
    ensure!(
        runtime.launch(&dispatch("expired-restore", image)?).await.is_err(),
        "expired reference restored a guest"
    );
    let tenant = TenantId::new("retention-owner")?;
    let worker = WorkerId::new("retention-proof")?;
    ensure!(
        !runtime.delete_snapshot(&tenant, &receipt.reference, &worker).await?,
        "expired capture remained deletable"
    );
    let replacement = parent.snapshot("expiry").await?;
    ensure!(
        replacement.reference.id != receipt.reference.id,
        "expiry reused the old snapshot generation"
    );
    ensure!(
        runtime
            .delete_snapshot(&tenant, &replacement.reference, &worker)
            .await?,
        "replacement capture was not retained"
    );
    ensure!(
        command(&child, "retention-child", &shell.read_file_script(&marker)).await? == b"retained\n",
        "expiry removed an independently restored child's bytes"
    );
    child.stop().await?;
    parent.stop().await?;
    runtime.recover().await?;
    println!("Cold retention proof passed expiry, restore refusal, quota reclamation and surviving child bytes.");
    Ok(())
}

async fn refuse_snapshot_while_busy(lease: &mut DarwinLease, id: &str, shell: GuestShell) -> Result<()> {
    let sleeper: RunCommandRequest = serde_json::from_value(json!({
        "lease_id":id,
        "cwd":"/",
        "command":["/bin/sh","-c",shell.busy_detached_command()],
        "timeout_seconds":15,
        "detached":true
    }))?;
    let RunCommandResponse::Started(started) = lease.control().exec(&sleeper).await? else {
        anyhow::bail!("busy detached command did not start");
    };
    ensure!(
        lease.snapshot("busy").await.is_err(),
        "capture accepted an active detached command"
    );
    if shell.busy_needs_explicit_stop() {
        let kill = serde_json::from_value(json!({
            "lease_id":id,
            "execution_id":started.execution_id,
        }))?;
        ensure!(
            matches!(
                lease.control().kill(&kill).await?,
                KillCommandResponse::Signaled | KillCommandResponse::AlreadyCompleted
            ),
            "busy job stop under explicit control failed"
        );
        let poll = serde_json::from_value(json!({
            "lease_id":id,
            "execution_id":started.execution_id,
        }))?;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match lease.control().poll(&poll).await? {
                PollCommandResponse::Completed(_) | PollCommandResponse::NotFound => break,
                PollCommandResponse::Running => {
                    ensure!(
                        Instant::now() < deadline,
                        "busy job did not stop under explicit control"
                    );
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                PollCommandResponse::Denied(_) => anyhow::bail!("busy job poll denied"),
            }
        }
    } else {
        tokio::time::sleep(Duration::from_secs(6)).await;
    }
    Ok(())
}

async fn command(lease: &DarwinLease, id: &str, script: &str) -> Result<Vec<u8>> {
    let req = serde_json::from_value(
        json!({"lease_id":id,"cwd":"/","command":["/bin/sh","-ec",script],"timeout_seconds":20}),
    )?;
    match lease.control().exec(&req).await? {
        RunCommandResponse::Completed(output) if output.exit_code == 0 => Ok(output.stdout),
        other => anyhow::bail!("guest command failed: {other:?}"),
    }
}

fn control_records(state: &Path) -> Result<Vec<ControlDisk>> {
    let mut records = Vec::new();
    for entry in std::fs::read_dir(state.join("darwin-guests"))? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with("guest-") {
            continue;
        }
        ensure!(entry.file_type()?.is_dir(), "owned guest state is not a directory");
        let path = entry.path().join("boot-control.img");
        ensure!(
            path.symlink_metadata()?.file_type().is_file(),
            "owned control record is not a regular file"
        );
        records.push(ControlDisk::read_from(std::fs::File::open(path)?)?);
    }
    Ok(records)
}

async fn private_probe(lease: &DarwinLease, id: &str, script: &str) -> Result<Vec<u8>> {
    let request = serde_json::from_value(
        json!({"lease_id":id,"cwd":"/","command":["/bin/sh","-ec",script],"timeout_seconds":20}),
    )?;
    match lease.control().exec(&request).await? {
        RunCommandResponse::Completed(output) if output.exit_code == 0 => Ok(output.stdout),
        _ => anyhow::bail!("private cold freshness probe failed"),
    }
}

const BOOT_PROBE_PATH: &str = "/tmp/cold-boot-identity-probe";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GuestShell {
    Native,
    MinimalWasm,
}

impl GuestShell {
    fn from_mode(mode: GuestExecutionMode) -> Self {
        if mode == GuestExecutionMode::Wasm {
            return Self::MinimalWasm;
        }
        Self::Native
    }

    fn marker_directory(self) -> &'static str {
        if self == Self::MinimalWasm {
            return "/tmp";
        }
        "/var/tmp"
    }

    fn read_file_script(self, path: &str) -> String {
        match self {
            Self::Native => format!("cat {path}"),
            Self::MinimalWasm => {
                format!("IFS= read -r line < {path} || [ -n \"$line\" ]; printf '%s\\n' \"$line\"")
            }
        }
    }

    fn random_sample_script(self) -> String {
        match self {
            Self::Native => "/bin/dd if=/dev/urandom bs=64 count=1 2>/dev/null".to_owned(),
            Self::MinimalWasm => format!("{BOOT_PROBE_PATH} getentropy"),
        }
    }

    fn busy_detached_command(self) -> &'static str {
        match self {
            Self::Native => "sleep 5",
            Self::MinimalWasm => "while :; do :; done",
        }
    }

    fn busy_needs_explicit_stop(self) -> bool {
        matches!(self, Self::MinimalWasm)
    }
}

#[test]
fn wasm_guest_shell_avoids_unavailable_tools() {
    let shell = GuestShell::from_mode(GuestExecutionMode::Wasm);
    assert_eq!(shell, GuestShell::MinimalWasm);
    assert_eq!(shell.marker_directory(), "/tmp");
    assert_eq!(shell.random_sample_script(), format!("{BOOT_PROBE_PATH} getentropy"));
    assert!(!shell.random_sample_script().contains("dd"));
    assert!(!shell.random_sample_script().contains("/dev/urandom"));
    assert_eq!(
        shell.read_file_script("/tmp/cold-fork-marker"),
        "IFS= read -r line < /tmp/cold-fork-marker || [ -n \"$line\" ]; printf '%s\\n' \"$line\""
    );
    assert!(!shell.read_file_script("/tmp/cold-fork-marker").contains("cat"));
    assert_eq!(shell.busy_detached_command(), "while :; do :; done");
    assert!(!shell.busy_detached_command().contains("sleep"));
    assert!(shell.busy_needs_explicit_stop());
}

#[test]
fn native_guest_shell_keeps_existing_tools() {
    let shell = GuestShell::from_mode(GuestExecutionMode::Native);
    assert_eq!(shell, GuestShell::Native);
    assert_eq!(shell.marker_directory(), "/var/tmp");
    assert_eq!(
        shell.random_sample_script(),
        "/bin/dd if=/dev/urandom bs=64 count=1 2>/dev/null"
    );
    assert_eq!(
        shell.read_file_script("/var/tmp/cold-fork-marker"),
        "cat /var/tmp/cold-fork-marker"
    );
    assert_eq!(shell.busy_detached_command(), "sleep 5");
    assert!(!shell.busy_needs_explicit_stop());
}

async fn install_boot_probe(lease: &DarwinLease, id: &str) -> Result<()> {
    let path = SystemEnv
        .var_os("TROGON_DARWIN_BOOT_IDENTITY_PROBE")
        .context("missing TROGON_DARWIN_BOOT_IDENTITY_PROBE")?;
    let bytes = std::fs::read(path)?;
    ensure!(!bytes.is_empty(), "cold boot identity probe is empty");
    let request =
        serde_json::from_value(json!({"lease_id":id,"files":[{"path":BOOT_PROBE_PATH,"content":bytes,"mode":448}]}))?;
    ensure!(
        matches!(
            lease.control().write_files(&request).await?,
            WriteFilesResponse::Written
        ),
        "cold boot identity probe upload refused"
    );
    let request = serde_json::from_value(json!({"lease_id":id,"path":BOOT_PROBE_PATH}))?;
    ensure!(
        matches!(lease.control().read_file(&request).await?, ReadFileResponse::Content { data } if data == bytes),
        "cold boot identity probe readback differs"
    );
    Ok(())
}

fn verify_distinct_credentials(state: &Path) -> Result<()> {
    let controls = control_records(state)?;
    ensure!(controls.len() == 2, "expected exact sibling owned control records");
    ensure!(
        controls[0].worker_ca != controls[1].worker_ca,
        "sibling worker trust reused"
    );
    ensure!(
        controls[0].guest_cert != controls[1].guest_cert,
        "sibling guest certificate reused"
    );
    ensure!(
        controls[0].guest_pkcs8 != controls[1].guest_pkcs8,
        "sibling guest private key reused"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a pinned pre-userspace Wasm template and the guest-linked boot identity probe"]
async fn operator_authenticated_ram_clones() -> Result<()> {
    let path = PathBuf::from(
        SystemEnv
            .var_os("TROGON_DARWIN_MANIFEST")
            .context("missing TROGON_DARWIN_MANIFEST")?,
    );
    let manifest: Value = serde_json::from_reader(std::fs::File::open(&path)?)?;
    ensure!(manifest["ram_template"].is_object(), "expected a pinned RAM template");
    let state = tempfile::tempdir()?;
    let runtime = DarwinRuntime::from_manifest(&path, state.path()).await?;
    runtime.preflight().await?;
    let dispatch = |id: &str| -> Result<ProviderDispatchPayload> {
        Ok(serde_json::from_value(json!({
            "lease_id":id,
            "target":{"worker_id":"ram-proof","attempt_id":id,"epoch":1},
            "request":{"tenant":"sandbox-conformance","provider_pref":["darwin_vm"],"ttl_seconds":600,
                "idempotency_key":id,"persistent":false,
                "spec":{"image":{"kind":"registry","reference":manifest["image"]},
                    "workspace":{"empty":{}},"platform":{"guest":runtime.guest()},
                    "cpu_seconds":60,"memory_mib":manifest["max_memory_mib"],"network_policy":"deny_all","working_dir":"/tmp"}}
        }))?)
    };
    let mut first = runtime.launch(&dispatch("first")?).await.context("first clone bind")?;
    command(&first, "first", "echo first > /tmp/clone-marker").await?;
    let mut second = runtime
        .launch(&dispatch("second")?)
        .await
        .context("second clone bind")?;
    verify_distinct_credentials(state.path())?;
    command(
        &second,
        "second",
        "test ! -e /tmp/clone-marker && echo second > /tmp/clone-marker",
    )
    .await?;
    let mut samples = Vec::new();
    for (guest, id, sibling) in [(&first, "first", "second"), (&second, "second", "first")] {
        let foreign = serde_json::from_value(json!({"lease_id":sibling,"path":"/tmp/clone-marker"}))?;
        ensure!(
            matches!(guest.control().read_file(&foreign).await?, ReadFileResponse::Denied(_)),
            "foreign lease read succeeded"
        );
        install_boot_probe(guest, id).await?;
        let sample = private_probe(guest, id, &GuestShell::MinimalWasm.random_sample_script()).await?;
        ensure!(
            sample.len() == 64 && !samples.contains(&sample),
            "invalid or repeated clone entropy"
        );
        samples.push(sample);
    }
    let read = GuestShell::MinimalWasm.read_file_script("/tmp/clone-marker");
    ensure!(command(&first, "first", &read).await? == b"first\n");
    first.stop().await?;
    ensure!(command(&second, "second", &read).await? == b"second\n");
    second.stop().await?;
    ensure!(
        control_records(state.path())?.is_empty(),
        "control records survived release"
    );
    runtime.recover().await?;
    Ok(())
}
