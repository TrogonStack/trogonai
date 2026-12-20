//! The guard that refuses a lease naming a guest platform the worker does not run.

use serde_json::{Value, json};
use trogon_sandbox_contract::{GuestArchitecture, GuestRuntime, SandboxSpec};
use trogon_sandbox_protocol::reject_unsupported_guest;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const ARM64: GuestRuntime = GuestRuntime::native_linux(GuestArchitecture::Arm64);

fn spec(platform: Value) -> Result<SandboxSpec, serde_json::Error> {
    serde_json::from_value(json!({
        "image": { "kind": "registry", "reference": { "registry": "ghcr.io", "repository": "acme/app" } },
        "workspace": { "empty": {} },
        "cpu_seconds": 10,
        "memory_mib": 512,
        "env": {},
        "platform": platform,
        "boot_mode": "entrypoint_default",
    }))
}

fn linux(architecture: &str) -> Value {
    json!({ "guest": { "os": "linux", "architecture": architecture } })
}

#[test]
fn a_matching_guest_is_allowed() -> TestResult {
    reject_unsupported_guest(&spec(linux("arm64"))?, Some(ARM64))?;
    Ok(())
}

#[test]
fn another_architecture_or_operating_system_is_refused() -> TestResult {
    let darwin = json!({ "guest": { "os": "darwin", "architecture": "arm64" } });
    for platform in [linux("amd64"), darwin] {
        let spec = spec(platform)?;
        let error = reject_unsupported_guest(&spec, Some(ARM64))
            .err()
            .ok_or("expected a rejection")?;
        assert_eq!(Some(error.requested()), spec.platform().guest);
        assert_eq!(error.advertised(), Some(ARM64));
    }
    Ok(())
}

#[test]
fn a_named_guest_is_refused_when_the_worker_advertises_none() -> TestResult {
    let error = reject_unsupported_guest(&spec(linux("arm64"))?, None)
        .err()
        .ok_or("expected a rejection")?;
    assert_eq!(error.advertised(), None);
    Ok(())
}

#[test]
fn a_spec_that_names_no_guest_runs_on_any_worker() -> TestResult {
    let unnamed = spec(json!({}))?;
    reject_unsupported_guest(&unnamed, Some(ARM64))?;
    reject_unsupported_guest(&unnamed, None)?;
    Ok(())
}
