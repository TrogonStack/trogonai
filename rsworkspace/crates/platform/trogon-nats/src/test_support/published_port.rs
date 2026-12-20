//! The host port of a started test container, for every fixture whatever it runs.

use std::net::Ipv4Addr;
use std::time::Duration;

use testcontainers_modules::testcontainers::{
    ContainerAsync, Image,
    bollard::{
        errors::Error as DockerError,
        models::{ContainerInspectResponse, PortBinding},
    },
    core::{IntoContainerPort, client::docker_client_instance},
};
use tokio::time::{Instant, timeout_at};

use super::{READY_POLL, READY_TIMEOUT};

#[cfg(test)]
mod tests;

/// How long one inspect call gets before the lookup asks again. bollard waits two minutes for a reply, and for its
/// body without end.
const INSPECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The host port that IPv4 clients reach TCP port `container_port` of a started container on. Panics when the engine
/// reports none within the readiness budget.
///
/// Use it instead of `ContainerAsync::get_host_port_ipv4`, which asks once and skips the bindings [`host_port`]
/// accepts with an empty `HostIp`.
pub async fn published_port<I: Image>(container: &ContainerAsync<I>, container_port: u16) -> u16 {
    let docker = docker_client_instance().await.expect("connect to the container engine");
    find_port(container_port, || docker.inspect_container(container.id(), None)).await
}

/// Docker reports the published port from its inspect data, which a loaded daemon can still be filling in
/// when `start` returns, so a lookup right after start can find none. Retry within the readiness budget, which also
/// bounds an `inspect` the engine never answers.
async fn find_port<Inspected>(container_port: u16, inspect: impl Fn() -> Inspected) -> u16
where
    Inspected: Future<Output = Result<ContainerInspectResponse, DockerError>>,
{
    let deadline = Instant::now() + READY_TIMEOUT;
    let mut last_reply = None;
    loop {
        let call_deadline = deadline.min(Instant::now() + INSPECT_TIMEOUT);
        if let Ok(reply) = timeout_at(call_deadline, inspect()).await {
            let bindings = reply.map(|inspected| reported_bindings(inspected, container_port));
            if let Some(port) = bindings.as_deref().ok().and_then(host_port) {
                return port;
            }
            last_reply = Some(bindings);
        }
        if Instant::now() >= deadline {
            panic!("{}", no_port_failure(container_port, last_reply.as_ref()));
        }
        tokio::time::sleep(READY_POLL).await;
    }
}

fn reported_bindings(inspected: ContainerInspectResponse, container_port: u16) -> Vec<PortBinding> {
    inspected
        .network_settings
        .and_then(|network| network.ports)
        .and_then(|mut ports| ports.remove(&container_port.tcp().to_string()))
        .flatten()
        .unwrap_or_default()
}

/// The host port a client reaches over IPv4. An empty or missing `HostIp` means every interface: Podman 4.9 reports
/// a port published without an address that way, where Docker says `0.0.0.0`.
fn host_port(bindings: &[PortBinding]) -> Option<u16> {
    bindings
        .iter()
        .filter(|binding| {
            binding
                .host_ip
                .as_deref()
                .filter(|host_ip| !host_ip.is_empty())
                .is_none_or(|host_ip| host_ip.parse::<Ipv4Addr>().is_ok())
        })
        .find_map(|binding| binding.host_port.as_deref()?.parse().ok())
}

/// What a port lookup that outlasted its budget says, from the engine's last reply, if it ever replied. Only an engine
/// that was silent or reported no binding may be slow; one that reported an unusable binding, or failed the lookup, is
/// named for that.
fn no_port_failure(container_port: u16, last_reply: Option<&Result<Vec<PortBinding>, DockerError>>) -> String {
    let cause = match last_reply {
        None => "the engine did not answer; the container engine is stalled, not a product failure".to_owned(),
        Some(Ok(bindings)) if bindings.is_empty() => {
            "the engine reported no binding; the container engine is overloaded, not a product failure".to_owned()
        }
        Some(Ok(bindings)) => format!("the engine reported only bindings the fixture cannot use: {bindings:?}"),
        Some(Err(error)) => format!("inspecting the container failed: {error}"),
    };
    format!(
        "test container startup timed out: no published port for container port {container_port} within {}s; {cause}",
        READY_TIMEOUT.as_secs()
    )
}
