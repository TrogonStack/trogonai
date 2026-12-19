use std::sync::atomic::{AtomicU32, Ordering};

use testcontainers_modules::nats::{Nats, NatsServerCmd};
use testcontainers_modules::testcontainers::{
    ContainerRequest, ImageExt, TestcontainersError,
    bollard::{Docker, errors::Error as BollardError},
    core::{IntoContainerPort, client::ClientError, client::docker_client_instance},
};
use uuid::Uuid;

use super::super::super::failed_start::tests::{has_network, taken_port};
use super::super::super::{NATS_CLIENT_PORT, START_ATTEMPTS, image};
use super::{is_port_collision, start_node};

fn request(name: &str, network: &str) -> ContainerRequest<Nats> {
    image(&NatsServerCmd::default())
        .with_container_name(name)
        .with_network(network)
}

async fn assert_no_container(docker: &Docker, name: &str) {
    assert!(
        matches!(
            docker.inspect_container(name, None).await,
            Err(BollardError::DockerResponseServerError { status_code: 404, .. })
        ),
        "container {name} was left behind"
    );
}

/// Starts a node whose first `taken` attempts publish on a port something else holds. Returns how many
/// attempts the start made, after checking that nothing of any of them is left in Docker.
async fn start_past_taken_ports(taken: usize) -> u32 {
    let network = format!("nats-node-{}", Uuid::now_v7().simple());
    let name = format!("{network}-0");
    let held: Vec<_> = (0..taken).map(|_| taken_port()).collect();
    let attempts = AtomicU32::new(0);

    let node = start_node(|| {
        let attempt = attempts.fetch_add(1, Ordering::Relaxed) as usize;
        match held.get(attempt) {
            Some((_, port)) => request(&name, &network).with_mapped_port(*port, NATS_CLIENT_PORT.tcp()),
            None => request(&name, &network),
        }
    })
    .await;

    let attempts = attempts.load(Ordering::Relaxed);
    drop(node);
    let docker = docker_client_instance().await.expect("connect to Docker");
    assert_no_container(&docker, &name).await;
    assert!(
        !has_network(&docker, &network).await,
        "network {network} was left behind"
    );
    attempts
}

#[tokio::test]
async fn a_node_whose_port_is_taken_starts_on_another_and_leaves_nothing_behind() {
    // Only the first attempt is forced onto a taken port. The replacement takes whichever port the daemon
    // picks, and on a host running other containers that one can be taken too, which the start retries
    // like any collision, so the count is bounded rather than fixed.
    let attempts = start_past_taken_ports(1).await;

    assert!(
        (2..=START_ATTEMPTS).contains(&attempts),
        "{attempts} attempts for one taken port"
    );
}

#[tokio::test]
async fn every_taken_port_costs_an_attempt_and_leaves_nothing_behind() {
    // Each attempt reuses the node's container name, so a container a failed attempt left behind would fail
    // the next one with a name conflict.
    assert_eq!(start_past_taken_ports(2).await, 3);
}

#[tokio::test]
async fn a_node_that_never_gets_a_port_gives_up_and_leaves_only_its_peers() {
    let network = format!("nats-node-{}", Uuid::now_v7().simple());
    let docker = docker_client_instance().await.expect("connect to Docker");
    let (_listener, port) = taken_port();
    let failing = |name: String| {
        let network = network.clone();
        tokio::spawn(async move {
            start_node(|| request(&name, &network).with_mapped_port(port, NATS_CLIENT_PORT.tcp())).await;
        })
    };

    let alone = format!("{network}-alone");
    assert!(failing(alone.clone()).await.is_err_and(|error| error.is_panic()));
    assert_no_container(&docker, &alone).await;
    assert!(
        !has_network(&docker, &network).await,
        "network {network} was left behind"
    );

    let peer_name = format!("{network}-0");
    let peer = start_node(|| request(&peer_name, &network)).await;
    let joining = format!("{network}-1");
    assert!(failing(joining.clone()).await.is_err_and(|error| error.is_panic()));
    assert_no_container(&docker, &joining).await;
    assert!(has_network(&docker, &network).await, "the peer lost its network");

    drop(peer);
    assert!(
        !has_network(&docker, &network).await,
        "network {network} was left behind"
    );
}

#[test]
fn only_a_taken_port_is_worth_another_node_attempt() {
    let start_failure = |status_code, message: &str| {
        TestcontainersError::Client(ClientError::StartContainer(BollardError::DockerResponseServerError {
            status_code,
            message: message.to_owned(),
        }))
    };

    for message in [
        "rootlessport listen tcp :39295: bind: address already in use",
        "driver failed programming external connectivity: Bind for 0.0.0.0:39295 failed: port is already allocated",
    ] {
        assert!(is_port_collision(&start_failure(500, message)), "{message}");
    }
    assert!(!is_port_collision(&start_failure(500, "OCI runtime create failed")));
    assert!(!is_port_collision(&start_failure(409, "address already in use")));
}
