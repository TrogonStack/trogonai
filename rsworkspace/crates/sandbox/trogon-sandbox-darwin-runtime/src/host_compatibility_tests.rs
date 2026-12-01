use super::*;
use serde_json::{Value, json};
use std::io::Write;
use trogon_sandbox_contract::{NativeSnapshotReceipt, WorkerId};
use trogon_std::env::{ReadEnv as _, SystemEnv};

const OWNER: &str = "sandbox-conformance";
const WORKER: &str = "native-host-compatibility-proof";
const MARKER: &[u8] = b"native-host-compatibility-v1\n";

fn record(value: Value) -> Result<()> {
    let path = SystemEnv
        .var_os("TROGON_DARWIN_COMPATIBILITY_JOURNAL")
        .context("missing compatibility journal")?;
    let mut output = OpenOptions::new().create(true).append(true).mode(0o600).open(path)?;
    serde_json::to_writer(&mut output, &value)?;
    output.write_all(b"\n")?;
    output.sync_all()?;
    Ok(())
}

fn finish<T>(work: Result<T>, cleanup: Result<()>) -> Result<T> {
    match (work, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(error)) => Err(error.context("guest cleanup failed")),
        (Err(error), Err(cleanup)) => Err(error.context(format!("guest cleanup also failed: {cleanup:#}"))),
    }
}

fn dispatch(runtime: &DarwinRuntime, id: &str, image: Value) -> Result<ProviderDispatchPayload> {
    Ok(serde_json::from_value(json!({
        "lease_id":id,"target":{"worker_id":WORKER,"attempt_id":id,"epoch":1},
        "request":{"tenant":OWNER,"provider_pref":["darwin_vm"],"ttl_seconds":600,
            "idempotency_key":id,"persistent":false,
            "spec":{"image":image,"workspace":{"empty":{}},"platform":{"guest":runtime.guest()},
                "cpu_seconds":120,"memory_mib":512,
                "network_policy":"deny_all","working_dir":"/tmp"}}
    }))?)
}

async fn command(lease: &DarwinLease, id: &str, script: &str) -> Result<Vec<u8>> {
    let request = serde_json::from_value(json!({"lease_id":id,"cwd":"/",
        "command":["/bin/sh","-ec",script],"timeout_seconds":20}))?;
    match lease.control().exec(&request).await? {
        trogon_sandbox_contract::RunCommandResponse::Completed(output) if output.exit_code == 0 => Ok(output.stdout),
        other => bail!("compatibility guest command failed: {other:?}"),
    }
}

async fn restored_marker(runtime: &DarwinRuntime, id: &str, receipt: &NativeSnapshotReceipt) -> Result<()> {
    let payload = dispatch(
        runtime,
        id,
        json!({"kind":"native_snapshot","reference":receipt.reference}),
    )?;
    let mut lease = runtime.launch(&payload).await?;
    let work = command(&lease, id, "cat /var/tmp/native-host-compatibility-marker").await;
    let observed = finish(work, lease.stop().await)?;
    ensure!(observed == MARKER, "restored guest did not retain the captured marker");
    Ok(())
}

async fn original_capture(path: &Path, state: &Path) -> Result<(NativeSnapshotReceipt, String)> {
    let runtime = DarwinRuntime::from_manifest(path, state).await?;
    runtime.preflight().await?;
    ensure!(matches!(
        runtime.backend.get(),
        Some(crate::preflight::Backend::AppleVirtualization)
    ));
    ensure!(runtime.supports_cold_snapshots());
    record(json!({"stage":"original_real_preflight_passed"}))?;
    let compatibility = runtime.manifest.snapshot_compatibility()?;
    let payload = dispatch(
        &runtime,
        "compat-parent",
        json!({"kind":"registry","reference":runtime.image()}),
    )?;
    let mut parent = runtime.launch(&payload).await?;
    let work = async {
        command(
            &parent,
            "compat-parent",
            "printf 'native-host-compatibility-v1\\n' > /var/tmp/native-host-compatibility-marker",
        )
        .await?;
        let receipt = parent.snapshot("compat-checkpoint").await?;
        restored_marker(&runtime, "compat-before", &receipt).await?;
        record(json!({"stage":"original_capture_and_positive_restore_passed",
            "reference":receipt.reference,"compatibility":compatibility}))?;
        Ok((receipt, compatibility))
    }
    .await;
    finish(work, parent.stop().await)
}

fn guest_directories(runtime: &DarwinRuntime) -> Result<Vec<std::ffi::OsString>> {
    let mut names = std::fs::read_dir(&runtime.directory)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

async fn changed_host_refusal(
    path: &Path,
    state: &Path,
    receipt: &NativeSnapshotReceipt,
    original: &str,
) -> Result<()> {
    let runtime = DarwinRuntime::from_manifest(path, state).await?;
    runtime.preflight().await?;
    ensure!(matches!(
        runtime.backend.get(),
        Some(crate::preflight::Backend::AppleVirtualization)
    ));
    ensure!(runtime.supports_cold_snapshots());
    record(json!({"stage":"changed_real_preflight_passed"}))?;
    let changed = runtime.manifest.snapshot_compatibility()?;
    ensure!(
        changed != original,
        "distinct verified host digests did not change compatibility"
    );
    let tenant = TenantId::new(OWNER)?;
    let worker = WorkerId::new(WORKER)?;
    let destination = state.join("refused-restore.img");
    let control = state.join("same-receipt-positive-control.img");
    runtime
        .snapshots
        .restore(&tenant, &worker, &receipt.reference, original, &control)?;
    std::fs::remove_file(control)?;
    let Err(error) = runtime
        .snapshots
        .restore(&tenant, &worker, &receipt.reference, &changed, &destination)
    else {
        bail!("incompatible custody restore unexpectedly succeeded");
    };
    ensure!(!destination.exists(), "refused custody restore created its destination");
    record(
        json!({"stage":"changed_custody_restore_refused_before_destination_effect",
        "original_compatibility":original,"changed_compatibility":changed,
        "same_tenant_worker_reference_positive_control":true,"error_chain":error.chain().map(ToString::to_string).collect::<Vec<_>>()}),
    )?;
    let before = guest_directories(&runtime)?;
    let payload = dispatch(
        &runtime,
        "compat-changed",
        json!({"kind":"native_snapshot","reference":receipt.reference}),
    )?;
    let error = match runtime.launch(&payload).await {
        Ok(mut lease) => {
            lease.stop().await?;
            bail!("changed-host public runtime launch unexpectedly succeeded")
        }
        Err(error) => error,
    };
    ensure!(
        guest_directories(&runtime)? == before,
        "refused launch retained new guest state"
    );
    record(json!({"stage":"changed_public_runtime_launch_refused",
        "error_chain":error.chain().map(ToString::to_string).collect::<Vec<_>>(),
        "guest_state_inventory_unchanged":true,
        "source_boundary":"launch_cancellable calls custody restore before constructing/spawning the VM host; no error-message classification"}))?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs Apple silicon, two distinct pinned entitled VM hosts, a provisioned guest image and root-owned bounded custody: set TROGON_DARWIN_MANIFEST, TROGON_DARWIN_CHANGED_HOST_MANIFEST and TROGON_DARWIN_COMPATIBILITY_JOURNAL and use --ignored"]
async fn operator_guest_changed_host_binary_compatibility() -> Result<()> {
    let original = PathBuf::from(
        SystemEnv
            .var_os("TROGON_DARWIN_MANIFEST")
            .context("missing original manifest")?,
    );
    let changed = PathBuf::from(
        SystemEnv
            .var_os("TROGON_DARWIN_CHANGED_HOST_MANIFEST")
            .context("missing changed manifest")?,
    );
    let a: Value = serde_json::from_reader(File::open(&original)?)?;
    let b: Value = serde_json::from_reader(File::open(&changed)?)?;
    let mut expected = a.clone();
    expected["host"] = b["host"].clone();
    ensure!(
        a["host"]["digest"] != b["host"]["digest"] && expected == b,
        "manifests must differ only in verified host descriptor"
    );
    let state = tempfile::Builder::new()
        .prefix("native-host-compatibility-")
        .tempdir()?
        .keep();
    record(json!({"stage":"starting","state_root":state,"original_host":a["host"],"changed_host":b["host"]}))?;
    let result: Result<()> = async {
        let (receipt, compatibility) = original_capture(&original, &state).await?;
        changed_host_refusal(&changed, &state, &receipt, &compatibility).await?;
        let runtime = DarwinRuntime::from_manifest(&original, &state).await?;
        runtime.preflight().await?;
        restored_marker(&runtime, "compat-after", &receipt).await?;
        ensure!(
            runtime
                .delete_snapshot(&TenantId::new(OWNER)?, &receipt.reference, &WorkerId::new(WORKER)?)
                .await?
        );
        runtime.recover().await?;
        ensure!(
            std::fs::read_dir(runtime.directory.join("cold-snapshots"))?
                .next()
                .is_none()
        );
        record(json!({"stage":"original_reopen_positive_restore_and_snapshot_delete_passed"}))?;
        drop(runtime);
        std::fs::remove_dir_all(&state)?;
        record(json!({"stage":"passed","state_absent":!state.exists()}))?;
        Ok(())
    }
    .await;
    if let Err(error) = &result {
        record(json!({"stage":"failed","state_root":state,
            "error_chain":error.chain().map(ToString::to_string).collect::<Vec<_>>()}))?;
    }
    result
}
