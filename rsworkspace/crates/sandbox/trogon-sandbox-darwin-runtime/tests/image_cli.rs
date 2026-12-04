use std::fs;
#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use anyhow::Result;
use serde_json::{Value, json};
#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
use trogon_sandbox_darwin_runtime::DarwinRuntime;

fn image_command(dir: &Path) -> Result<Command> {
    let artifact = dir.join("asset");
    fs::write(&artifact, b"local image test")?;
    // Bazel bakes the binary in relative to the runfiles root, and the child
    // changes directory below, so the path is made absolute first.
    let mut command = Command::new(std::path::absolute(env!("CARGO_BIN_EXE_trogon-sandbox-darwin-image"))?);
    command
        .current_dir(dir)
        .arg("--image")
        .arg(format!("registry.example.test/guest@sha256:{}", "a".repeat(64)));
    let host = dir.join("host");
    fs::write(&host, b"local host test")?;
    command.arg("--host").arg(host);
    for flag in ["--kernel", "--initrd", "--disk"] {
        command.arg(flag).arg(&artifact);
    }
    command.args([
        "--max-cpus",
        "1",
        "--max-memory-mib",
        "16",
        "--startup-seconds",
        "30",
        "--output",
        "worker.json",
    ]);
    Ok(command)
}

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
#[tokio::test]
async fn native_workspace_grants_require_positive_host_preflight() -> Result<()> {
    for (backend, live_mount, eligible) in [
        ("apple_virtualization", Some(true), true),
        ("apple_virtualization", Some(false), false),
        ("apple_virtualization", None, false),
    ] {
        let dir = tempfile::tempdir()?;
        let mut command = image_command(dir.path())?;
        let workspace = dir.path().join("workspace");
        fs::create_dir(&workspace)?;
        let grants = json!([
            {"tenant":"read-team","directory":"workspace"},
            {"tenant":"edit-team","directory":"workspace","writable":true},
        ]);
        fs::write(dir.path().join("shares.json"), serde_json::to_vec(&grants)?)?;
        let mut report = json!({
            "available":true, "backend":backend, "guest_arch":"arm64", "cold_disk_snapshot":false
        });
        if let Some(value) = live_mount {
            report["live_mount"] = json!(value);
        }
        let host = dir.path().join("host");
        fs::write(&host, format!("#!/bin/sh\necho '{report}'\n"))?;
        fs::set_permissions(&host, fs::Permissions::from_mode(0o700))?;
        let output = command.args(["--workspace-shares", "shares.json"]).output()?;
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let runtime = DarwinRuntime::from_manifest(&dir.path().join("worker.json"), dir.path()).await?;
        let result = runtime.preflight().await;
        assert_eq!(result.is_ok(), eligible, "{report}: {result:?}");
        if eligible {
            assert_eq!(runtime.boot_profile().shares.len(), 2);
        }
    }
    Ok(())
}

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
#[tokio::test]
async fn configured_model_relay_requires_a_matching_host_binary() -> Result<()> {
    for report_support in [None, Some(false), Some(true)] {
        let dir = tempfile::tempdir()?;
        let mut command = image_command(dir.path())?;
        let mut report = json!({
            "available":true, "backend":"apple_virtualization", "guest_arch":"arm64",
            "cold_disk_snapshot":false, "live_mount":true
        });
        if let Some(value) = report_support {
            report["model_relay"] = json!(value);
        }
        let host = dir.path().join("host");
        fs::write(&host, format!("#!/bin/sh\necho '{report}'\n"))?;
        fs::set_permissions(&host, fs::Permissions::from_mode(0o700))?;
        let output = command
            .args([
                "--model-relay-tenant",
                "test-tenant",
                "--model-relay-host-port",
                "18080",
            ])
            .output()?;
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let path = dir.path().join("worker.json");
        let manifest: Value = serde_json::from_slice(&fs::read(&path)?)?;
        assert_eq!(
            manifest["model_relay"],
            json!({"tenant":"test-tenant", "host_port":18080})
        );
        let runtime = DarwinRuntime::from_manifest(&path, dir.path()).await?;
        assert_eq!(runtime.preflight().await.is_ok(), report_support == Some(true));
    }
    Ok(())
}

#[test]
fn bounded_snapshots_and_tenant_mounts_are_written_without_overwriting_a_manifest() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("inputs");
    let workspace = config.join("team=copy");
    fs::create_dir_all(&workspace)?;
    let grants = config.join("shares.json");
    fs::write(
        &grants,
        serde_json::to_vec(&json!([
            {"tenant":"read-team", "directory":"team=copy"},
            {"tenant":"edit-team", "directory":"team=copy", "writable":true},
        ]))?,
    )?;
    let mut command = image_command(dir.path())?;
    command.arg("--workspace-shares").arg(&grants).args([
        "--cold-snapshot-retention-seconds",
        "300",
        "--snapshot-max-count-per-tenant",
        "0",
        "--snapshot-max-bytes-per-tenant",
        "1048576",
    ]);
    let output = command.output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let file = dir.path().join("worker.json");
    let original = fs::read(&file)?;
    let spec: Value = serde_json::from_slice(&original)?;
    assert_eq!(
        spec["cold_disk_snapshots"],
        json!({
            "retention_seconds":300, "max_snapshots_per_tenant":0, "max_bytes_per_tenant":1048576,
        })
    );
    let directory = workspace.canonicalize()?;
    assert_eq!(
        spec["shares"],
        json!([
            {"tenant":"read-team", "directory":directory, "writable":false},
            {"tenant":"edit-team", "directory":directory, "writable":true}
        ])
    );
    assert!(!command.output()?.status.success());
    assert_eq!(fs::read(file)?, original);
    Ok(())
}

#[test]
fn writable_workspace_ancestor_is_refused() -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs::create_dir_all(dir.path().join("workspaces/project"))?;
    fs::write(
        dir.path().join("shares.json"),
        serde_json::to_vec(&json!([
            {"tenant":"build", "directory":"workspaces", "writable":true},
            {"tenant":"review", "directory":"workspaces/project"},
        ]))?,
    )?;
    let output = image_command(dir.path())?
        .args(["--workspace-shares", "shares.json"])
        .output()?;
    assert!(!output.status.success(), "accepted nested workspace grants");
    assert!(String::from_utf8_lossy(&output.stderr).contains("writable workspace grant contains another grant"));
    assert!(!dir.path().join("worker.json").exists());
    Ok(())
}

#[test]
fn incompatible_or_invalid_operator_settings_leave_no_manifest() -> Result<()> {
    for options in [
        vec!["--qemu-accelerator", "tcg", "--metal"],
        vec!["--qemu-accelerator", "hvf", "--metal"],
        vec!["--qemu-accelerator", "hvf", "--snapshot-max-count-per-tenant", "1"],
        vec!["--qemu-accelerator", "hvf", "--workspace-shares", "shares.json"],
        vec!["--qemu-accelerator", "tcg", "--workspace-shares", "shares.json"],
        vec![
            "--module",
            "asset",
            "--packed-disk-digest",
            "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "--snapshot-max-bytes-per-tenant",
            "0",
        ],
        vec!["--qemu-accelerator", "unknown"],
    ] {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("shares.json"), "[]")?;
        let output = image_command(dir.path())?.args(&options).output()?;
        assert_eq!(output.status.code(), Some(2), "{options:?}");
        assert!(!dir.path().join("worker.json").exists());
    }
    for share in [
        json!({"tenant":"team","directory":""}),
        json!({"tenant":"team","directory":"missing"}),
        json!({"tenant":"team","directory":"asset"}),
        json!({"tenant":"","directory":"."}),
        json!({"tenant":"team","directory":".","writeable":true}),
    ] {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("shares.json"), serde_json::to_vec(&[share])?)?;
        let output = image_command(dir.path())?
            .args(["--workspace-shares", "shares.json"])
            .output()?;
        assert!(!output.status.success());
        assert!(!dir.path().join("worker.json").exists());
    }
    Ok(())
}

#[test]
fn defaults_keep_snapshot_limits_absent_and_preserve_explicit_zero() -> Result<()> {
    for (options, expected) in [
        (vec![], Value::Null),
        (
            vec!["--snapshot-max-count-per-tenant", "0"],
            json!({"max_snapshots_per_tenant":0}),
        ),
        (
            vec!["--snapshot-max-bytes-per-tenant", "0"],
            json!({"max_bytes_per_tenant":0}),
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let output = image_command(dir.path())?.args(&options).output()?;
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let spec: Value = serde_json::from_slice(&fs::read(dir.path().join("worker.json"))?)?;
        if expected.is_null() {
            assert!(spec.get("cold_disk_snapshots").is_none());
        } else {
            assert_eq!(spec.get("cold_disk_snapshots"), Some(&expected));
        }
        for field in ["shares", "structured_file_ops", "application_preview", "metal"] {
            assert!(spec.get(field).is_none(), "default manifest included {field}");
        }
        assert!(spec.get("qemu_accelerator").is_none());
        assert_eq!(spec.get("module").is_some(), options.contains(&"--module"));
    }
    Ok(())
}

#[test]
fn enabled_optional_services_stay_true_in_the_operator_manifest() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let output = image_command(dir.path())?
        .args(["--structured-file-ops", "--application-preview", "--metal"])
        .output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let spec: Value = serde_json::from_slice(&fs::read(dir.path().join("worker.json"))?)?;
    for field in ["structured_file_ops", "application_preview", "metal"] {
        assert_eq!(spec.get(field), Some(&Value::Bool(true)));
    }
    assert!(spec.get("shares").is_none());
    assert!(spec.get("cold_disk_snapshots").is_none());
    Ok(())
}
