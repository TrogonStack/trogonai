use std::net::TcpListener;
use std::sync::atomic::{AtomicU32, Ordering};

use testcontainers_modules::nats::{Nats, NatsServerCmd};
use testcontainers_modules::testcontainers::{
    ContainerRequest, ImageExt, TestcontainersError,
    bollard::{Docker, errors::Error as BollardError},
    core::{IntoContainerPort, client::ClientError, client::docker_client_instance},
};
use uuid::Uuid;

use super::super::super::{NATS_CLIENT_PORT, image};
use super::{is_port_collision, start_node};

fn request(name: &str, network: &str) -> ContainerRequest<Nats> {
    image(&NatsServerCmd::default())
        .with_container_name(name)
        .with_network(network)
}

/// Holds a host port for as long as the listener lives, so publishing a container on it collides.
fn taken_port() -> (TcpListener, u16) {
    let listener = TcpListener::bind(("0.0.0.0", 0)).expect("take a host port");
    let port = listener.local_addr().expect("taken port").port();
    (listener, port)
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

async fn has_network(docker: &Docker, name: &str) -> bool {
    match docker.inspect_network(name, None).await {
        Ok(_) => true,
        Err(BollardError::DockerResponseServerError { status_code: 404, .. }) => false,
        Err(error) => panic!("inspect network {name}: {error}"),
    }
}

#[tokio::test]
async fn a_node_whose_port_is_taken_starts_on_another_and_leaves_nothing_behind() {
    let network = format!("nats-node-{}", Uuid::now_v7().simple());
    let name = format!("{network}-0");
    let (_listener, port) = taken_port();
    let attempts = AtomicU32::new(0);

    let node = start_node(&name, Some(&network), || {
        match attempts.fetch_add(1, Ordering::Relaxed) {
            0 => request(&name, &network).with_mapped_port(port, NATS_CLIENT_PORT.tcp()),
            _ => request(&name, &network),
        }
    })
    .await;

    assert_eq!(attempts.load(Ordering::Relaxed), 2);
    drop(node);
    let docker = docker_client_instance().await.expect("connect to Docker");
    assert_no_container(&docker, &name).await;
    assert!(
        !has_network(&docker, &network).await,
        "network {network} was left behind"
    );
}

#[tokio::test]
async fn a_node_that_never_gets_a_port_gives_up_and_leaves_only_its_peers() {
    let network = format!("nats-node-{}", Uuid::now_v7().simple());
    let docker = docker_client_instance().await.expect("connect to Docker");
    let (_listener, port) = taken_port();
    let failing = |name: String, unshared: bool| {
        let network = network.clone();
        tokio::spawn(async move {
            let unshared_network = unshared.then_some(network.as_str());
            start_node(&name, unshared_network, || {
                request(&name, &network).with_mapped_port(port, NATS_CLIENT_PORT.tcp())
            })
            .await;
        })
    };

    let alone = format!("{network}-alone");
    assert!(failing(alone.clone(), true).await.is_err_and(|error| error.is_panic()));
    assert_no_container(&docker, &alone).await;
    assert!(
        !has_network(&docker, &network).await,
        "network {network} was left behind"
    );

    let peer_name = format!("{network}-0");
    let peer = start_node(&peer_name, Some(&network), || request(&peer_name, &network)).await;
    let joining = format!("{network}-1");
    assert!(
        failing(joining.clone(), false)
            .await
            .is_err_and(|error| error.is_panic())
    );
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
