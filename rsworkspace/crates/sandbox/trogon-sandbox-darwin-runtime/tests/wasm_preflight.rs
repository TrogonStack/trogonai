use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use trogon_sandbox_contract::Digest;
use trogon_sandbox_darwin_runtime::{DarwinRuntime, digest_boot_file};

#[tokio::test]
async fn wasm_doctor_receives_verified_module_base_assets_and_boot_limits() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let host = root.join("host");
    fs::write(
        &host,
        r#"#!/bin/sh
printf '%s\n' "$@" > "$(dirname "$0")/doctor.args"
printf '%s\n' '{"available":true,"backend":"wasmtime","guest_arch":"arm64","live_mount":false,"cold_disk_snapshot":true}'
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
    let artifact =
        |name: &str| -> Result<Value> { Ok(json!({"path":name,"digest":digest_boot_file(&root.join(name))?})) };
    let digest = Digest::from_sha256([2; 32]);
    let manifest = root.join("manifest.json");
    let mut value = json!({
        "image":{"registry":"","repository":"synthetic","digest":Digest::from_sha256([1;32])},
        "host":artifact("host")?,"kernel":artifact("kernel")?,"initrd":artifact("initrd")?,"disk":artifact("disk")?,
        "module":artifact("module")?,"packed_disk_digest":digest,"boot_args":"console=synthetic single argument",
        "max_memory_mib":64,"max_cpus":1,"startup_seconds":4
    });
    fs::write(&manifest, serde_json::to_vec(&value)?)?;
    DarwinRuntime::preflight_manifest(&manifest).await?;
    let actual = fs::read_to_string(root.join("doctor.args"))?;
    let mut expected = vec!["--doctor".to_owned()];
    for (flag, argument) in [
        ("--module", root.join("module").display().to_string()),
        ("--disk", root.join("disk").display().to_string()),
        ("--disk-sha256", digest.hex().to_owned()),
        ("--initrd", root.join("initrd").display().to_string()),
        ("--kernel", root.join("kernel").display().to_string()),
        ("--memory-mib", "64".to_owned()),
        ("--cpus", "1".to_owned()),
        ("--boot-args", "console=synthetic single argument".to_owned()),
    ] {
        expected.extend([flag.to_owned(), argument]);
    }
    ensure!(
        actual.lines().eq(expected.iter().map(String::as_str)),
        "doctor arguments changed"
    );
    let template = root.join("template");
    fs::write(&template, b"pre-identity template")?;
    fs::set_permissions(&template, fs::Permissions::from_mode(0o600))?;
    let mut cloned = value.clone();
    cloned["boot_args"] = json!("serial=3 -trgclone");
    cloned["ram_template"] = artifact("template")?;
    fs::write(&manifest, serde_json::to_vec(&cloned)?)?;
    DarwinRuntime::preflight_manifest(&manifest).await?;
    expected.pop();
    expected.extend([
        "serial=3 -trgclone".to_owned(),
        "--ram-template".to_owned(),
        template.canonicalize()?.display().to_string(),
        "--ram-template-sha256".to_owned(),
        digest_boot_file(&template)?.hex().to_owned(),
    ]);
    let actual = fs::read_to_string(root.join("doctor.args"))?;
    ensure!(
        actual.lines().eq(expected.iter().map(String::as_str)),
        "doctor omitted RAM template pin"
    );
    fs::remove_file(root.join("doctor.args"))?;
    fs::write(&template, b"changed template")?;
    ensure!(DarwinRuntime::preflight_manifest(&manifest).await.is_err());
    ensure!(!root.join("doctor.args").exists(), "changed template reached doctor");
    fs::write(&manifest, serde_json::to_vec(&value)?)?;
    fs::write(root.join("module"), "changed after pin")?;
    ensure!(DarwinRuntime::preflight_manifest(&manifest).await.is_err());
    ensure!(!root.join("doctor.args").exists(), "changed module reached doctor");
    value["module"] = artifact("module")?;
    value["max_cpus"] = json!(2);
    fs::write(&manifest, serde_json::to_vec(&value)?)?;
    ensure!(DarwinRuntime::preflight_manifest(&manifest).await.is_err());
    ensure!(
        !root.join("doctor.args").exists(),
        "unsupported Wasm CPU count reached doctor"
    );
    Ok(())
}
