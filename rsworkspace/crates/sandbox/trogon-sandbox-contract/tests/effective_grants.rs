use serde_json::{Value, json};
use trogon_sandbox_contract::{LeaseGrant, SandboxSpec};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn spec(extra: Value) -> Result<SandboxSpec, Box<dyn std::error::Error>> {
    let mut wire = json!({
        "image": { "kind": "registry", "reference": { "registry": "ghcr.io", "repository": "acme/app" } },
        "workspace": { "empty": {} },
        "cpu_seconds": 10,
        "memory_mib": 512,
    });
    if let (Some(wire), Some(extra)) = (wire.as_object_mut(), extra.as_object()) {
        wire.extend(extra.clone());
    }
    Ok(serde_json::from_value(wire)?)
}

fn lines(spec: &SandboxSpec) -> Vec<String> {
    LeaseGrant::of(spec).iter().map(ToString::to_string).collect()
}

#[test]
fn a_lease_lists_what_it_can_reach_network_first() -> TestResult {
    let spec = spec(json!({
        "network_policy": { "user_defined": {
            "rules": [{ "domain": "*.example.com", "action": "pass_through" }],
            "allow_ranges": ["10.0.0.0/8"],
            "deny_ranges": [],
            "denied_domains": [],
            "opaque_tunnels": "allow",
        } },
        "privileged": true,
        "exposed_ports": [8080],
        "mounts": [
            { "source": { "backend": "s3", "bucket": "team-data", "prefix": "" }, "mount_path": "/mnt/out", "readonly": false },
            { "source": { "backend": "s3", "bucket": "team-data", "prefix": "" }, "mount_path": "/mnt/in", "readonly": true },
        ],
        "drives": [
            { "drive_id": { "tenant": "acme", "name": "d0" }, "mount_path": "/mnt/d0" },
            { "drive_id": { "tenant": "acme", "name": "d1" }, "mount_path": "/mnt/d1", "mode": "read_only" },
        ],
        "wasi_capabilities": {
            "preopens": [{ "host_dir": "/tmp/scratch", "guest_path": "/data", "readonly": false }],
            "allowed_egress": [{ "host": "example.com", "port": 443 }],
        },
        "secret_bindings": [{
            "name": "WITHHELD",
            "target": { "env": "WITHHELD" },
            "mode": "deny",
            "inject_hosts": ["api.example.com"],
            "source": {
                "provider": "registry",
                "pull_secret_id": "registry-pull",
                "scope": { "kind": "registry_pull", "repository_glob": "*" },
                "ttl_seconds": 60,
            },
        }, {
            "name": "API_TOKEN",
            "target": { "env": "API_TOKEN" },
            "mode": "mask",
            "inject_hosts": ["api.example.com"],
            "source": {
                "provider": "registry",
                "pull_secret_id": "registry-pull",
                "scope": { "kind": "registry_pull", "repository_glob": "*" },
                "ttl_seconds": 60,
            },
        }],
    }))?;
    assert_eq!(
        lines(&spec),
        vec![
            "network: *.example.com passes through uninspected",
            "network: 10.0.0.0/8 allowed by address",
            "network: opaque tunnels pass through uninspected",
            "runs privileged",
            "inbound: port 8080 exposed",
            "filesystem: remote mount at /mnt/out writable",
            "filesystem: drive d0 at /mnt/d0 writable",
            "secret: API_TOKEN substituted for api.example.com",
            "wasi: /data preopened read-write",
            "wasi: may connect to example.com:443",
        ]
    );
    Ok(())
}

#[test]
fn a_spec_without_a_network_policy_reaches_every_destination() -> TestResult {
    assert_eq!(lines(&spec(json!({}))?), vec!["network: every destination"]);
    assert!(lines(&spec(json!({ "network_policy": "deny_all" }))?).is_empty());
    Ok(())
}
