use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use anyhow::Result;
use serde_json::{Value, json};
use trogon_sandbox_contract::{Digest, GuestExecutionMode};
use trogon_sandbox_darwin_runtime::{DarwinRuntime, digest_boot_file};

#[test]
fn packed_disk_digest_help_points_to_packer() -> Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_trogon-sandbox-darwin-image"))
        .arg("--help")
        .output()?;
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout)?;
    assert!(
        help.contains("trogon-sandbox-pack-disk"),
        "packed disk digest help must identify the command that prints it"
    );
    Ok(())
}

fn image_command(dir: &Path) -> Result<Command> {
    image_command_with_limits(dir, 1, 16)
}

fn image_command_with_limits(dir: &Path, cpus: u32, memory_mib: u32) -> Result<Command> {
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
    command
        .arg("--max-cpus")
        .arg(cpus.to_string())
        .arg("--max-memory-mib")
        .arg(memory_mib.to_string())
        .args(["--startup-seconds", "30", "--output", "worker.json"]);
    Ok(command)
}

fn wasm_assets(dir: &Path) -> Result<Digest> {
    fs::write(dir.join("core.wasm"), b"\0asm\x01\0\0\0")?;
    fs::write(
        dir.join("asset"),
        serde_json::to_vec(&json!({"totalBytes":64 * (1 << 20)}))?,
    )?;
    Ok(Digest::from_sha256([0x42; 32]))
}

#[tokio::test]
async fn wasm_manifest_builder_pins_assets_and_round_trips_the_runtime_contract() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut command = image_command_with_limits(dir.path(), 1, 2048)?;
    let packed = wasm_assets(dir.path())?;
    command
        .args(["--module", "core.wasm", "--packed-disk-digest"])
        .arg(packed.as_str())
        .args([
            "--boot-args",
            "console=synthetic single argument",
            "--structured-file-ops",
            "--application-preview",
            "--cold-snapshot-retention-seconds",
            "300",
            "--snapshot-max-count-per-tenant",
            "0",
            "--snapshot-max-bytes-per-tenant",
            "0",
        ]);
    let output = command.output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let file = dir.path().join("worker.json");
    let original = fs::read(&file)?;
    let manifest: Value = serde_json::from_slice(&original)?;
    assert_eq!(
        manifest["module"],
        json!({
            "path":dir.path().join("core.wasm").canonicalize()?,
            "digest":digest_boot_file(&dir.path().join("core.wasm"))?,
        })
    );
    assert_eq!(manifest["packed_disk_digest"], serde_json::to_value(&packed)?);
    assert_ne!(manifest["packed_disk_digest"], manifest["disk"]["digest"]);
    for (field, path) in [
        ("host", "host"),
        ("kernel", "asset"),
        ("initrd", "asset"),
        ("disk", "asset"),
    ] {
        assert_eq!(
            manifest[field],
            json!({
                "path":dir.path().join(path).canonicalize()?,
                "digest":digest_boot_file(&dir.path().join(path))?,
            })
        );
    }
    assert_eq!(manifest["boot_args"], "console=synthetic single argument");
    assert_eq!(manifest["max_cpus"], 1);
    assert_eq!(manifest["max_memory_mib"], 2048);
    assert_eq!(manifest["startup_seconds"], 30);
    assert_eq!(manifest["structured_file_ops"], true);
    assert_eq!(manifest["application_preview"], true);
    assert_eq!(
        manifest["cold_disk_snapshots"],
        json!({
            "retention_seconds":300, "max_snapshots_per_tenant":0, "max_bytes_per_tenant":0,
        })
    );
    for field in ["shares", "metal", "model_relay", "git_relay", "qemu_accelerator"] {
        assert!(
            manifest.get(field).is_none(),
            "Wasm manifest unexpectedly included {field}"
        );
    }
    let runtime = DarwinRuntime::from_manifest(&file, &dir.path().join("state")).await?;
    assert_eq!(runtime.guest().execution_mode, GuestExecutionMode::Wasm);
    assert_eq!(runtime.boot_profile().max_cpus.get(), 1);
    assert_eq!(runtime.boot_profile().max_memory_mib.get(), 2048);
    assert_eq!(runtime.boot_profile().disk_mib.map(std::num::NonZeroU32::get), Some(64));
    assert!(!command.output()?.status.success());
    assert_eq!(fs::read(&file)?, original);
    fs::write(dir.path().join("core.wasm"), b"changed after manifest creation")?;
    let refused_state = dir.path().join("refused-state");
    assert!(DarwinRuntime::from_manifest(&file, &refused_state).await.is_err());
    assert!(!refused_state.exists());
    Ok(())
}

#[test]
fn wasm_builder_refuses_unsupported_resources_and_native_features_before_output() -> Result<()> {
    for (cpus, memory, options) in [
        (2, 16, vec![]),
        (1, 2049, vec![]),
        (1, 16, vec!["--metal"]),
        (1, 16, vec!["--workspace-shares", "shares.json"]),
        (
            1,
            16,
            vec!["--model-relay-tenant", "team", "--model-relay-host-port", "18080"],
        ),
        (
            1,
            16,
            vec!["--git-relay-tenant", "team", "--git-relay-socket-root", "git"],
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let mut command = image_command_with_limits(dir.path(), cpus, memory)?;
        let packed = wasm_assets(dir.path())?;
        fs::create_dir(dir.path().join("workspace"))?;
        fs::create_dir(dir.path().join("git"))?;
        fs::set_permissions(dir.path().join("git"), fs::Permissions::from_mode(0o700))?;
        fs::write(
            dir.path().join("shares.json"),
            serde_json::to_vec(&json!([
                {"tenant":"team", "directory":"workspace"},
            ]))?,
        )?;
        let output = command
            .args(["--module", "core.wasm", "--packed-disk-digest"])
            .arg(packed.as_str())
            .args(&options)
            .output()?;
        assert!(
            !output.status.success(),
            "accepted Wasm {cpus} CPU/{memory} MiB/{options:?}"
        );
        assert!(!dir.path().join("worker.json").exists());
    }
    Ok(())
}

#[test]
fn wasm_builder_requires_paired_typed_digest_and_regular_module_inputs() -> Result<()> {
    for options in [
        vec!["--module", "core.wasm"],
        vec![
            "--packed-disk-digest",
            "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ],
        vec!["--module", "core.wasm", "--packed-disk-digest", "not-a-digest"],
        vec![
            "--module",
            "missing",
            "--packed-disk-digest",
            "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ],
        vec![
            "--module",
            ".",
            "--packed-disk-digest",
            "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ],
    ] {
        let dir = tempfile::tempdir()?;
        let mut command = image_command(dir.path())?;
        wasm_assets(dir.path())?;
        let output = command.args(&options).output()?;
        assert!(!output.status.success(), "accepted invalid Wasm inputs {options:?}");
        assert!(!dir.path().join("worker.json").exists());
    }
    Ok(())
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
        vec!["--module", "asset"],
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
        assert!(spec.get("packed_disk_digest").is_none());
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

#[test]
fn ram_template_cli_pins_private_wasm_input_only() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut command = image_command(dir.path())?;
    let packed = wasm_assets(dir.path())?;
    let path = dir.path().join("template");
    fs::write(&path, b"pre-identity template")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    command.args(["--ram-template", "template"]);
    assert!(!command.output()?.status.success());
    command
        .args(["--module", "core.wasm", "--packed-disk-digest"])
        .arg(packed.as_str());
    assert!(!command.output()?.status.success());
    command.args(["--boot-args", "serial=3 -trgclone"]);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
    assert!(!command.output()?.status.success());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    let output = command.output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let manifest: Value = serde_json::from_slice(&fs::read(dir.path().join("worker.json"))?)?;
    assert_eq!(
        manifest["ram_template"],
        json!({"path":path.canonicalize()?,"digest":digest_boot_file(&path)?})
    );
    Ok(())
}
