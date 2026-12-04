use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use trogon_sandbox_darwin_runtime::digest_boot_file;

const WORKER: &str = env!("CARGO_BIN_EXE_trogon-sandbox-darwin-worker");

fn doctor() -> Command {
    let mut cli = Command::new(WORKER);
    cli.env_clear().arg("doctor");
    cli
}

fn status(stdout: &[u8]) -> Result<String> {
    let report: Value = serde_json::from_slice(stdout)?;
    let checks = report["checks"].as_array().context("expected diagnostic checks")?;
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["name"], "Darwin manifest and host");
    if checks[0]["status"] == "fail" {
        assert!(checks[0]["fix"].as_str().is_some_and(|fix| !fix.is_empty()));
    }
    Ok(checks[0]["status"].as_str().context("expected check status")?.into())
}

#[test]
fn doctor_help_and_missing_manifest_are_available_without_startup_configuration() -> Result<()> {
    let help = doctor().arg("--help").output()?;
    assert_eq!(help.status.code(), Some(0));
    let help = String::from_utf8(help.stdout)?;
    assert!(help.contains("Usage: trogon-sandbox-darwin-worker doctor"));
    assert!(help.contains("--manifest"));
    assert!(help.contains("--json"));

    let missing = doctor().arg("--json").output()?;
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(status(&missing.stdout)?, "fail");
    Ok(())
}

fn manifest_at(dir: &Path) -> Result<std::path::PathBuf> {
    let host = dir.join("host");
    fs::write(
        &host,
        r#"#!/bin/sh
set -eu
[ "$#" -eq 1 ] && [ "$1" = --doctor ] || exit 2
printf 'probe\n' >> "${0%/*}/calls"
printf '%s\n' '{"available":true,"backend":"apple_virtualization","guest_arch":"arm64","live_mount":false,"cold_disk_snapshot":false}'
"#,
    )?;
    fs::set_permissions(&host, fs::Permissions::from_mode(0o700))?;
    let boot = dir.join("boot");
    fs::write(&boot, b"synthetic fixture")?;
    let digest = digest_boot_file(&boot)?;
    let artifact = json!({"path": "boot", "digest": digest});
    let manifest = dir.join("manifest.json");
    fs::write(
        &manifest,
        serde_json::to_vec(&json!({
            "image": {"registry": "", "repository": "synthetic", "digest": digest},
            "host": {"path": "host", "digest": digest_boot_file(&host)?},
            "kernel": artifact, "initrd": artifact, "disk": artifact, "boot_args": "",
            "max_memory_mib": 64, "max_cpus": 1, "startup_seconds": 3,
        }))?,
    )?;
    Ok(manifest)
}

#[test]
fn only_a_verified_manifest_runs_the_host_probe_and_doctor_never_creates_state() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let manifest = manifest_at(dir.path())?;
    let state = dir.path().join("absent-state");
    let run = || {
        doctor()
            .arg("--json")
            .env("TROGON_SANDBOX_DARWIN_MANIFEST", &manifest)
            .env("TROGON_SANDBOX_DARWIN_STATE_DIR", &state)
            .env("TROGON_SANDBOX_NATS_URL", "nats://127.0.0.1:1")
            .output()
    };
    let valid = run()?;
    assert_eq!(valid.status.code(), Some(0));
    assert_eq!(status(&valid.stdout)?, "pass");
    let calls = dir.path().join("calls");
    assert_eq!(fs::read(&calls)?, b"probe\n");
    assert!(!state.exists());

    fs::write(dir.path().join("boot"), b"changed after pinning")?;
    let mismatch = run()?;
    assert_eq!(mismatch.status.code(), Some(1));
    assert_eq!(status(&mismatch.stdout)?, "fail");
    assert!(String::from_utf8(mismatch.stderr)?.contains("boot artifact digest mismatch"));
    assert_eq!(fs::read(calls)?, b"probe\n");
    assert!(!state.exists());
    Ok(())
}
