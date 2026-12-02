use trogon_sandbox_contract::{BootMode, NetworkPolicy, SandboxImage, SandboxSpec, WorkspaceSource};

use crate::{AdmittedSpec, GuestRegistryPolicy, SpecAdmissionError};

/// Refuses every spec field the wasmCloud worker cannot honour, instead of silently ignoring it.
///
/// Accepted: a registry image, an empty workspace, env, `cpu_seconds`, `memory_mib`, and an unset or
/// deny-all network policy. Everything else that asks for a capability is refused.
pub struct SpecAdmission;

impl SpecAdmission {
    pub fn admit(spec: &SandboxSpec) -> Result<AdmittedSpec, SpecAdmissionError> {
        Self::with_registries(spec, &GuestRegistryPolicy::default())
    }

    pub(crate) fn with_registries(
        spec: &SandboxSpec,
        policy: &GuestRegistryPolicy,
    ) -> Result<AdmittedSpec, SpecAdmissionError> {
        let SandboxImage::Registry { reference, pull_secret } = spec.image() else {
            return Err(SpecAdmissionError::UnsupportedImage);
        };
        if pull_secret.is_some() {
            return Err(SpecAdmissionError::PullSecret);
        }
        policy.check(&reference.registry)?;
        if !matches!(spec.workspace(), WorkspaceSource::Empty(_)) {
            return Err(SpecAdmissionError::Workspace);
        }
        if let Some(grant) = spec.wasi_capabilities() {
            if !grant.preopens.is_empty() {
                return Err(SpecAdmissionError::Preopens);
            }
            if !grant.allowed_egress.is_empty() {
                return Err(SpecAdmissionError::AllowedEgress);
            }
        }
        if !spec.mounts().is_empty() {
            return Err(SpecAdmissionError::Mounts);
        }
        if !spec.drives().is_empty() {
            return Err(SpecAdmissionError::Drives);
        }
        if !spec.exposed_ports().is_empty() {
            return Err(SpecAdmissionError::ExposedPorts);
        }
        if spec.boot_mode() != BootMode::EntrypointDefault {
            return Err(SpecAdmissionError::BootOverride);
        }
        if !spec.secret_bindings().is_empty() {
            return Err(SpecAdmissionError::Secrets);
        }
        if spec.snapshot_out().is_some() {
            return Err(SpecAdmissionError::Snapshots);
        }
        if !matches!(spec.network_policy(), None | Some(NetworkPolicy::DenyAll)) {
            return Err(SpecAdmissionError::Network);
        }
        if !spec.platform().is_default() {
            return Err(SpecAdmissionError::Platform);
        }
        if spec.vcpu_millis().is_some() {
            return Err(SpecAdmissionError::VcpuMillis);
        }
        if spec.disk_mib().is_some() {
            return Err(SpecAdmissionError::DiskMib);
        }
        if spec.working_dir().is_some() {
            return Err(SpecAdmissionError::WorkingDir);
        }
        if spec.user().is_some() {
            return Err(SpecAdmissionError::User);
        }
        if spec.privileged().is_granted() {
            return Err(SpecAdmissionError::Privileged);
        }
        if spec.fs_policy().is_some() {
            return Err(SpecAdmissionError::FsPolicy);
        }
        Ok(AdmittedSpec {
            image: reference.clone(),
            env: spec.env().clone(),
            memory_mib: spec.memory_mib(),
            cpu_seconds: spec.cpu_seconds(),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn base() -> Value {
        json!({
            "image": { "kind": "registry", "reference": { "registry": "ghcr.io", "repository": "acme/app" } },
            "workspace": { "empty": {} },
            "env": { "A": "b" },
            "cpu_seconds": 10,
            "memory_mib": 512,
        })
    }

    fn spec_with(overrides: Value) -> SandboxSpec {
        let mut wire = base();
        for (key, value) in overrides.as_object().expect("object") {
            wire[key] = value.clone();
        }
        serde_json::from_value(wire).expect("a valid spec")
    }

    fn refused(overrides: Value) -> SpecAdmissionError {
        SpecAdmission::admit(&spec_with(overrides)).expect_err("refused")
    }

    #[test]
    fn pull_secrets_are_refused_with_a_typed_error() {
        assert_eq!(
            refused(json!({
                "image": {
                    "kind": "registry",
                    "reference": { "registry": "ghcr.io", "repository": "acme/app" },
                    "pull_secret": "tenant-registry-secret"
                }
            })),
            SpecAdmissionError::PullSecret
        );
    }

    #[test]
    fn loopback_and_publish_registries_require_an_exact_allowlist_entry() {
        let publish = "publish.example";
        let empty = GuestRegistryPolicy::new(publish, &[]);
        let allowed = GuestRegistryPolicy::new(publish, &["localhost:5000".to_owned(), publish.to_owned()]);
        for registry in [
            "localhost",
            "nested.localhost:5000",
            "127.3.0.5",
            "[::1]:5000",
            "publish.example:443",
            "publish.example.",
        ] {
            let spec = spec_with(json!({
                "image": { "kind": "registry", "reference": { "registry": registry, "repository": "acme/app" } }
            }));
            assert!(
                matches!(
                    SpecAdmission::with_registries(&spec, &empty),
                    Err(SpecAdmissionError::GuestRegistry)
                ),
                "{registry}"
            );
            assert!(SpecAdmission::with_registries(&spec, &allowed).is_err(), "{registry}");
        }
        for registry in ["localhost:5000", publish, "ghcr.io"] {
            let spec = spec_with(json!({
                "image": { "kind": "registry", "reference": { "registry": registry, "repository": "acme/app" } }
            }));
            assert!(SpecAdmission::with_registries(&spec, &allowed).is_ok(), "{registry}");
        }
        assert!(allowed.allows_loopback_http("localhost:5000"));
        assert!(!allowed.allows_loopback_http("localhost:5001"));
        assert!(!allowed.allows_loopback_http(publish));
    }

    #[test]
    fn a_plain_spec_is_admitted() {
        let admitted = SpecAdmission::admit(&spec_with(json!({}))).expect("admitted");
        assert_eq!(admitted.env()["A"], "b");
        assert_eq!(admitted.memory_mib().get(), 512);
        assert_eq!(admitted.cpu_seconds().get(), 10);
        assert_eq!(admitted.image().repository, "acme/app");
    }

    #[test]
    fn a_deny_all_network_and_empty_grants_are_admitted() {
        SpecAdmission::admit(&spec_with(json!({
            "network_policy": "deny_all",
            "wasi_capabilities": {},
        })))
        .expect("admitted");
    }

    #[test]
    fn refuses_a_snapshot_image() {
        let wire = json!({ "image": {
            "kind": "snapshot_tag",
            "tag": { "tenant": "acme", "name": "nightly" },
            "artifact_type": "sandbox_rootfs_v1",
            "create_from": { "kind": "registry", "reference": { "registry": "ghcr.io", "repository": "acme/app" } },
        }});
        assert_eq!(refused(wire), SpecAdmissionError::UnsupportedImage);
    }

    #[test]
    fn refuses_a_host_mount_workspace() {
        assert_eq!(
            refused(json!({ "workspace": { "host_mount": { "path": "/work", "readonly": true } } })),
            SpecAdmissionError::Workspace
        );
    }

    #[test]
    fn refuses_preopens() {
        let wire = json!({ "wasi_capabilities": {
            "preopens": [{ "host_dir": "/tmp/scratch", "guest_path": "/data", "readonly": false }],
        }});
        assert_eq!(refused(wire), SpecAdmissionError::Preopens);
    }

    #[test]
    fn refuses_allowed_egress() {
        let wire = json!({ "wasi_capabilities": { "allowed_egress": [{ "host": "example.com", "port": 443 }] }});
        assert_eq!(refused(wire), SpecAdmissionError::AllowedEgress);
    }

    #[test]
    fn refuses_mounts() {
        let wire = json!({ "mounts": [{
            "source": { "backend": "s3", "bucket": "team-data", "prefix": "inputs/" },
            "mount_path": "/mnt/inputs",
            "readonly": true,
        }]});
        assert_eq!(refused(wire), SpecAdmissionError::Mounts);
    }

    #[test]
    fn refuses_drives() {
        let wire = json!({ "drives": [
            { "drive_id": { "tenant": "acme", "name": "d0" }, "mount_path": "/mnt/d0", "mode": "read_only" }
        ]});
        assert_eq!(refused(wire), SpecAdmissionError::Drives);
    }

    #[test]
    fn refuses_exposed_ports() {
        assert_eq!(
            refused(json!({ "exposed_ports": [8080] })),
            SpecAdmissionError::ExposedPorts
        );
    }

    #[test]
    fn refuses_a_boot_override() {
        assert_eq!(
            refused(json!({ "boot_mode": "bare" })),
            SpecAdmissionError::BootOverride
        );
    }

    #[test]
    fn refuses_secret_bindings() {
        let wire = json!({
            "network_policy": { "user_defined": {
                "rules": [{ "domain": "api.example.com" }],
                "allow_ranges": [],
                "deny_ranges": [],
            } },
            "secret_bindings": [{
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
        });
        assert_eq!(refused(wire), SpecAdmissionError::Secrets);
    }

    #[test]
    fn refuses_snapshot_output() {
        let wire = json!({ "snapshot_out": {
            "artifact_type": "sandbox_rootfs_v1",
            "target_repository": "snapshots/acme",
        }});
        assert_eq!(refused(wire), SpecAdmissionError::Snapshots);
    }

    #[test]
    fn refuses_an_allow_all_network() {
        assert_eq!(
            refused(json!({ "network_policy": "allow_all" })),
            SpecAdmissionError::Network
        );
    }

    #[test]
    fn refuses_a_user_defined_network() {
        let wire = json!({ "network_policy": { "user_defined": {
            "rules": [{ "domain": "example.com" }],
            "allow_ranges": [],
            "deny_ranges": [],
        }}});
        assert_eq!(refused(wire), SpecAdmissionError::Network);
    }

    #[test]
    fn refuses_platform_options() {
        assert_eq!(
            refused(json!({ "platform": { "git_safe_directories": ["/work"] } })),
            SpecAdmissionError::Platform
        );
    }

    #[test]
    fn refuses_vcpu_and_disk_resources() {
        assert_eq!(refused(json!({ "vcpu_millis": 500 })), SpecAdmissionError::VcpuMillis);
        assert_eq!(refused(json!({ "disk_mib": 2048 })), SpecAdmissionError::DiskMib);
    }

    #[test]
    fn refuses_working_dir_user_and_privileged() {
        assert_eq!(
            refused(json!({ "working_dir": "/srv" })),
            SpecAdmissionError::WorkingDir
        );
        assert_eq!(refused(json!({ "user": "1000:1000" })), SpecAdmissionError::User);
        assert_eq!(refused(json!({ "privileged": true })), SpecAdmissionError::Privileged);
    }

    #[test]
    fn refuses_an_fs_policy() {
        let wire = json!({ "fs_policy": { "deny_read": [{ "kind": "literal", "path": "/etc/shadow" }] } });
        assert_eq!(refused(wire), SpecAdmissionError::FsPolicy);
    }
}
