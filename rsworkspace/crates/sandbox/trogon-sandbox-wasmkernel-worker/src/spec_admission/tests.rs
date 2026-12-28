use std::num::NonZeroU32;

use serde_json::{Value, json};
use trogon_sandbox_contract::CapabilitySupport;

use super::*;
use crate::capability_profile;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn profile() -> TestResult<ProviderCapabilityProfile> {
    Ok(capability_profile(&"alpine".parse()?, 2, 512, NonZeroU32::MIN))
}

fn dispatch() -> Value {
    json!({
        "lease_id": "lease",
        "request": {
            "tenant": "acme",
            "provider_pref": ["wasmkernel"],
            "spec": {
                "image": {"kind": "registry", "reference": {"registry": "", "repository": "alpine"}},
                "workspace": {"empty": {}},
                "cpu_seconds": 10,
                "memory_mib": 512,
                "env": {},
            },
            "ttl_seconds": 60,
            "idempotency_key": "key",
        },
        "target": {"worker_id": "worker", "attempt_id": "attempt", "epoch": 1},
    })
}

/// The dispatch with each `(pointer, value)` set. The last part of a pointer may be new.
fn with(changes: &[(&str, Value)]) -> TestResult<ProviderDispatchPayload> {
    let mut dispatch = dispatch();
    for (pointer, value) in changes {
        let (parent, field) = pointer.rsplit_once('/').ok_or("not a pointer")?;
        dispatch
            .pointer_mut(parent)
            .and_then(Value::as_object_mut)
            .ok_or("no such object")?
            .insert(field.to_owned(), value.clone());
    }
    Ok(serde_json::from_value(dispatch)?)
}

fn admitted(changes: &[(&str, Value)]) -> TestResult<AdmittedSpec> {
    Ok(admit(&with(changes)?, &profile()?)?)
}

/// The refusal's text, which names what to change.
fn refused(changes: &[(&str, Value)]) -> TestResult<String> {
    match admit(&with(changes)?, &profile()?) {
        Ok(_) => Err(format!("admitted {changes:?}").into()),
        Err(error) => Ok(error.to_string()),
    }
}

#[test]
fn a_plain_lease_runs_as_the_guests_user_in_its_home() -> TestResult {
    let spec = admitted(&[])?;
    assert_eq!(spec.place(None), (Who::User, "/home/user"));
    assert_eq!(spec.place(Some(Who::Root)), (Who::Root, "/root"));
    assert!(spec.env.is_empty());
    Ok(())
}

#[test]
fn user_working_dir_and_env_are_taken_over() -> TestResult {
    let spec = admitted(&[
        ("/request/spec/user", json!("root")),
        ("/request/spec/working_dir", json!("/srv/app")),
        ("/request/spec/env", json!({"A": "1"})),
    ])?;
    assert_eq!(spec.place(None), (Who::Root, "/srv/app"));
    // A request that names an account starts in that account's home.
    assert_eq!(spec.place(Some(Who::User)), (Who::User, "/home/user"));
    assert_eq!(spec.env.get(&EnvVarName::new("A")?).map(String::as_str), Some("1"));
    Ok(())
}

#[test]
fn what_the_sandbox_has_anyway_is_admitted() -> TestResult {
    for change in [
        ("/request/spec/network_policy", json!("deny_all")),
        ("/request/spec/boot_mode", json!("bare")),
        ("/request/spec/vcpu_millis", json!(2000)),
        ("/request/isolation_tier", json!("emulated_vm")),
        (
            "/request/spec/platform",
            json!({"guest": {"os": "linux", "architecture": "arm64", "execution_mode": "emulated"}}),
        ),
        ("/request/native", json!({"wasmkernel": {}})),
    ] {
        admitted(&[change])?;
    }
    admitted(&[("/request/name", json!("box")), ("/request/persistent", json!(false))])?;
    Ok(())
}

#[test]
fn a_field_the_sandbox_cannot_honour_is_refused_by_name() -> TestResult {
    let image = |repository: &str| json!({"kind": "registry", "reference": {"registry": "", "repository": repository}});
    let user_defined = json!({"user_defined": {"rules": [], "allow_ranges": [], "deny_ranges": []}});
    let volume = json!({"s3_volume": {"bucket": "bucket", "prefix": "", "mode": "read_only"}});
    let clone = json!({"clone": {"url": "https://example.com/r", "sha": "a", "base_sha": null, "auth": {"none": {}}}});
    let guest = |guest: Value| json!({ "guest": guest });
    for (change, named) in [
        (
            ("/request/provider_pref", json!(["wasmkernel", "local_docker"])),
            "provider_pref",
        ),
        (("/request/isolation_tier", json!("micro_vm")), "isolation_tier"),
        (("/request/region", json!("us")), "region"),
        (("/request/fallback_regions", json!(["us"])), "region"),
        (("/request/prewarm", json!(true)), "prewarm"),
        (("/request/name", json!("box")), "persistent"),
        (("/request/native", json!({"wasmkernel": {"cpus": 4}})), "cpus"),
        (
            ("/request/required_capabilities", json!({"needs_cpu_time_limit": true})),
            "capability",
        ),
        (
            ("/request/required_capabilities", json!({"needs_terminal": true})),
            "capability",
        ),
        (("/request/spec/image", image("debian")), "image"),
        (("/request/spec/workspace", volume), "workspace"),
        (("/request/spec/workspace", clone), "workspace"),
        (
            (
                "/request/spec/workspace",
                json!({"host_mount": {"path": "/srv", "readonly": true}}),
            ),
            "workspace",
        ),
        (("/request/spec/exposed_ports", json!([8080])), "exposed_ports"),
        (("/request/spec/network_policy", json!("allow_all")), "network_policy"),
        (("/request/spec/network_policy", user_defined), "network_policy"),
        (("/request/spec/memory_mib", json!(1024)), "memory"),
        (("/request/spec/vcpu_millis", json!(1000)), "vcpu"),
        (("/request/spec/disk_mib", json!(1024)), "disk"),
        (("/request/spec/privileged", json!(true)), "privileged"),
        (("/request/spec/user", json!("nobody")), "user"),
        (("/request/spec/user", json!("0")), "user"),
        (("/request/spec/working_dir", json!("app")), "working_dir"),
        (("/request/spec/working_dir", json!("/a\u{0}b")), "working_dir"),
        (("/request/spec/env", json!({"A.B": "1"})), "env"),
        (("/request/spec/env", json!({"SANDBOX_EXECUTION_ID": "1"})), "env"),
        (
            ("/request/spec/platform", json!({"git_safe_directories": ["/srv"]})),
            "platform",
        ),
        (
            (
                "/request/spec/platform",
                guest(json!({"os": "linux", "architecture": "amd64"})),
            ),
            "guest",
        ),
        // Emulation is slow enough that the contract wants it asked for by name.
        (
            (
                "/request/spec/platform",
                guest(json!({"os": "linux", "architecture": "arm64"})),
            ),
            "guest",
        ),
    ] {
        let text = refused(std::slice::from_ref(&change))?;
        assert!(text.contains(named), "{change:?}: {text}");
    }
    Ok(())
}

#[test]
fn an_image_with_a_pull_secret_or_a_snapshot_is_refused() -> TestResult {
    let reference = json!({"registry": "", "repository": "alpine"});
    let native = json!({"provider": "wasmkernel", "id": "save-1"});
    for image in [
        json!({"kind": "registry", "reference": reference, "pull_secret": "secret"}),
        json!({"kind": "native_snapshot", "reference": native}),
    ] {
        let text = refused(&[("/request/spec/image", image)])?;
        assert!(text.contains("template"), "{text}");
    }
    Ok(())
}

#[test]
fn variables_that_would_crowd_out_every_command_are_refused() -> TestResult {
    let env = |bytes: usize| {
        let parts: serde_json::Map<String, Value> = (0..bytes / 1024)
            .map(|n| (format!("A{n:03}"), json!("x".repeat(1020))))
            .collect();
        [("/request/spec/env", Value::Object(parts))]
    };
    admitted(&env(MAX_LEASE_ENV_BYTES))?;
    assert!(refused(&env(MAX_LEASE_ENV_BYTES + 1024))?.contains("env is over"));
    Ok(())
}

#[test]
fn the_profile_is_what_decides_about_privileges() -> TestResult {
    let mut profile = profile()?;
    profile.isolation.supports_privileged = CapabilitySupport::Supported;
    admit(&with(&[("/request/spec/privileged", json!(true))])?, &profile)?;
    Ok(())
}
