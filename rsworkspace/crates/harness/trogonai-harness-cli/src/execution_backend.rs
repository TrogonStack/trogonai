//! Native composition for explicitly selected command execution environments.

mod constants;

use std::io;
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;

pub(crate) use constants::BACKEND_VARIABLE;
use std::io::Read;
use trogonai_harness_exec_docker::{DockerBackend, OwnerId};
use trogonai_harness_host::{Entropy, Environment, PipelineSpawn, ProcessSpawn};
use trogonai_harness_host_native::NativeProcessSpawn;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Selection {
    Direct,
    Docker,
}

impl Selection {
    pub(crate) fn read(environment: &dyn Environment) -> io::Result<Self> {
        let selection = match environment.var(BACKEND_VARIABLE).as_deref() {
            None | Some("direct") => Self::Direct,
            Some("docker") => Self::Docker,
            Some(_) => {
                return Err(io::Error::other(
                    "TROGONAI_AGENT_EXECUTION_BACKEND must be direct or docker",
                ));
            }
        };
        if selection == Self::Direct && environment.var("TROGONAI_AGENT_EGRESS_POLICY").is_some() {
            return Err(io::Error::other(
                "TROGONAI_AGENT_EGRESS_POLICY requires TROGONAI_AGENT_EXECUTION_BACKEND=docker",
            ));
        }
        Ok(selection)
    }
}

pub(crate) fn is_docker(environment: &dyn Environment) -> bool {
    environment.var(BACKEND_VARIABLE).as_deref() == Some("docker")
}

pub(crate) struct Composition {
    pub(crate) pipeline: Arc<dyn PipelineSpawn>,
    pub(crate) process: Arc<dyn ProcessSpawn>,
    pub(crate) isolated: bool,
}

pub(crate) fn compose(
    environment: &dyn Environment,
    workspace: &Path,
    entropy: &dyn Entropy,
) -> io::Result<Composition> {
    match Selection::read(environment)? {
        Selection::Direct => {
            let direct = Arc::new(NativeProcessSpawn::new());
            Ok(Composition {
                pipeline: direct.clone(),
                process: direct,
                isolated: false,
            })
        }
        Selection::Docker => {
            let image = environment.var("TROGONAI_AGENT_DOCKER_IMAGE").ok_or_else(|| {
                io::Error::other("Docker execution requires TROGONAI_AGENT_DOCKER_IMAGE pinned by SHA256 digest")
            })?;
            let owner = match environment.var("TROGONAI_AGENT_DOCKER_OWNER") {
                Some(owner) => owner,
                None => {
                    let mut bytes = [0; 16];
                    entropy.fill(&mut bytes);
                    trogonai_harness_types::hex::encode(&bytes)
                }
            };
            let owner = OwnerId::new(owner).map_err(io::Error::other)?;
            let mut backend = DockerBackend::new(workspace, image, owner).map_err(io::Error::other)?;
            if let Some(policy_path) = environment.var("TROGONAI_AGENT_EGRESS_POLICY") {
                let mut json = String::new();
                std::fs::File::open(policy_path)?
                    .take(131_073)
                    .read_to_string(&mut json)?;
                if json.len() > 131_072 {
                    return Err(io::Error::other("egress policy exceeds byte limit"));
                }
                let config = trogonai_harness_egress::EgressConfig::from_json(&json, |name| environment.var(name))
                    .map_err(io::Error::other)?;
                // Selection already ran at startup and failed the launch on a
                // bad file, so this is the validated set or none: no fallback.
                let proxy = trogonai_harness_egress::EgressProxy::start(
                    config,
                    trogonai_harness_host_native::tls_roots::process_extra_roots(),
                )
                .map_err(io::Error::other)?;
                backend = backend.with_egress(Arc::new(ProxyLease(proxy)));
            }
            let backend = Arc::new(backend);
            Ok(Composition {
                pipeline: backend.clone(),
                process: backend,
                isolated: true,
            })
        }
    }
}

pub(crate) fn admit_surface(selection: Selection, arguments: &[String]) -> io::Result<()> {
    if selection == Selection::Docker && arguments.first().map(String::as_str) != Some("ask") {
        return Err(io::Error::other(
            "Docker execution supports headless `trogonai-agent ask` only; interactive, ACP, and foreground launch surfaces are unavailable",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod integration_tests;

#[cfg(test)]
mod egress_integration_tests;

struct ProxyLease(trogonai_harness_egress::EgressProxy);
impl trogonai_harness_exec_docker::EgressBroker for ProxyLease {
    fn connection_token(&self) -> &[u8; 32] {
        self.0.connection_token()
    }
    fn local_addr(&self) -> std::net::SocketAddr {
        self.0.local_addr()
    }
    fn ca_pem(&self) -> &str {
        self.0.ca_pem()
    }
}
impl Drop for ProxyLease {
    fn drop(&mut self) {
        let count = self.0.warning_count();
        if count != 0 {
            let _ = writeln!(
                io::stderr().lock(),
                "trogonai-agent: egress observed {count} request(s) outside the configured allowlist"
            );
        }
    }
}
