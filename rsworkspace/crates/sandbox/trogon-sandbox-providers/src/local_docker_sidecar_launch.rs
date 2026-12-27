use std::collections::HashMap;
use std::path::PathBuf;

/// Return value of the egress sidecar launch: the sidecar container id, the
/// host path of the policy file bind-mounted into it and the host port
/// endpoints the sidecar's network namespace publishes, kept as a named struct
/// so callers cannot accidentally swap them.
pub(crate) struct EgressSidecarLaunch {
    pub(crate) container_id: String,
    pub(crate) policy_file_path: PathBuf,
    pub(crate) port_endpoints: HashMap<u16, String>,
}

/// Where the egress sidecar is placed: its container name, the Docker
/// network mode it owns before the workload joins it, and the workload's
/// exposed ports, which the sidecar publishes because it owns the namespace.
pub(crate) struct EgressSidecarPlacement<'a> {
    pub(crate) container_name: &'a str,
    pub(crate) network_mode: &'a str,
    pub(crate) exposed_ports: &'a [u16],
}
