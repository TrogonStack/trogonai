use std::fmt;

use crate::{
    DomainPattern, DriveMountMode, DriveName, MountAccess, MountPath, NetworkGrant, Port, SandboxSpec, SecretMode,
    SecretName,
};

/// Access a lease starts with that no runtime decision covers, or a protection weaker than the default: what an
/// operator needs to see to know what the lease can reach.
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum LeaseGrant {
    /// Egress the network policy lets through; every destination when the spec names no policy.
    Network(NetworkGrant),
    /// The sandbox runs privileged.
    Privileged,
    /// Inbound connections reach `port`.
    ExposedPort { port: Port },
    /// A remote mount at `path` the lease can write.
    WritableMount { path: MountPath },
    /// The tenant drive `drive` at `path`, writable.
    WritableDrive { drive: DriveName, path: MountPath },
    /// The secret `name` is substituted into requests to `hosts`. A binding in `deny` mode is never injected, so
    /// it grants nothing.
    Secret {
        name: SecretName,
        hosts: Vec<DomainPattern>,
    },
    /// A host directory preopened to the WASI guest at `guest_path`.
    WasiPreopen { guest_path: String, access: MountAccess },
    /// The WASI guest may connect to `host:port`.
    WasiEgress { host: String, port: Port },
}

impl LeaseGrant {
    /// The grants a lease created from `spec` starts with, network first.
    pub fn of(spec: &SandboxSpec) -> Vec<Self> {
        let mut grants: Vec<Self> = NetworkGrant::of(spec.network_policy())
            .into_iter()
            .map(Self::Network)
            .collect();
        if spec.privileged().is_granted() {
            grants.push(Self::Privileged);
        }
        grants.extend(
            spec.exposed_ports()
                .iter()
                .map(|port| Self::ExposedPort { port: *port }),
        );
        grants.extend(
            spec.mounts()
                .iter()
                .filter(|mount| !mount.access.is_read_only())
                .map(|mount| Self::WritableMount {
                    path: mount.mount_path.clone(),
                }),
        );
        grants.extend(
            spec.drives()
                .iter()
                .filter(|drive| matches!(drive.mode, DriveMountMode::ReadWrite))
                .map(|drive| Self::WritableDrive {
                    drive: drive.drive_id.name.clone(),
                    path: drive.mount_path.clone(),
                }),
        );
        grants.extend(
            spec.secret_bindings()
                .bindings()
                .iter()
                .filter(|binding| binding.mode() == SecretMode::Mask)
                .map(|binding| Self::Secret {
                    name: binding.name().clone(),
                    hosts: binding.inject_hosts().hosts().to_vec(),
                }),
        );
        if let Some(wasi) = spec.wasi_capabilities() {
            grants.extend(wasi.preopens.iter().map(|preopen| Self::WasiPreopen {
                guest_path: preopen.guest_path().to_string(),
                access: preopen.access(),
            }));
            grants.extend(wasi.allowed_egress.iter().map(|rule| Self::WasiEgress {
                host: rule.host().to_string(),
                port: rule.port(),
            }));
        }
        grants
    }
}

impl fmt::Display for LeaseGrant {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(grant) => grant.fmt(formatter),
            Self::Privileged => formatter.write_str("runs privileged"),
            Self::ExposedPort { port } => write!(formatter, "inbound: port {port} exposed"),
            Self::WritableMount { path } => write!(formatter, "filesystem: remote mount at {path} writable"),
            Self::WritableDrive { drive, path } => write!(formatter, "filesystem: drive {drive} at {path} writable"),
            Self::Secret { name, hosts } => {
                let hosts: Vec<String> = hosts.iter().map(ToString::to_string).collect();
                write!(formatter, "secret: {name} substituted for {}", hosts.join(", "))
            }
            Self::WasiPreopen { guest_path, access } => write!(
                formatter,
                "wasi: {guest_path} preopened {}",
                if access.is_read_only() {
                    "read-only"
                } else {
                    "read-write"
                }
            ),
            Self::WasiEgress { host, port } => write!(formatter, "wasi: may connect to {host}:{port}"),
        }
    }
}
