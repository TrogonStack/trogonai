use std::net::TcpListener;
use std::sync::atomic::{AtomicU32, Ordering};

use testcontainers_modules::nats::{Nats, NatsServerCmd};
use testcontainers_modules::testcontainers::{
    ContainerRequest, ImageExt,
    bollard::{Docker, errors::Error as BollardError},
    core::{IntoContainerPort, client::docker_client_instance},
};
use uuid::Uuid;

use super::super::{NATS_CLIENT_PORT, TestServer, image};

/// Marks the containers one test asked for, since an unnamed server has nothing else to find them by.
const OWNER: &str = "org.trogonai.test-owner";

fn request(owner: &str) -> ContainerRequest<Nats> {
    image(&NatsServerCmd::default())
        .with_network(owner)
        .with_label(OWNER, owner)
}

/// Holds a host port for as long as the listener lives, so publishing a container on it collides.
pub(in crate::test_support) fn taken_port() -> (TcpListener, u16) {
    let listener = TcpListener::bind(("0.0.0.0", 0)).expect("take a host port");
    let port = listener.local_addr().expect("taken port").port();
    (listener, port)
}

async fn containers(docker: &Docker, owner: &str) -> usize {
    super::labelled(docker, OWNER, owner)
        .await
        .expect("list containers")
        .len()
}

pub(in crate::test_support) async fn has_network(docker: &Docker, name: &str) -> bool {
    match docker.inspect_network(name, None).await {
        Ok(_) => true,
        Err(BollardError::DockerResponseServerError { status_code: 404, .. }) => false,
        Err(error) => panic!("inspect network {name}: {error}"),
    }
}

#[tokio::test]
async fn a_failed_attempt_of_an_unnamed_server_is_removed_before_the_next() {
    let owner = format!("nats-unnamed-{}", Uuid::now_v7().simple());
    let docker = docker_client_instance().await.expect("connect to Docker");
    let (_listener, port) = taken_port();
    let attempts = AtomicU32::new(0);

    let server = TestServer::start_retrying(|| match attempts.fetch_add(1, Ordering::Relaxed) {
        0 => request(&owner).with_mapped_port(port, NATS_CLIENT_PORT.tcp()),
        _ => request(&owner),
    })
    .await;

    assert_eq!(attempts.load(Ordering::Relaxed), 2);
    assert_eq!(
        containers(&docker, &owner).await,
        1,
        "only the running server should remain"
    );
    drop(server);
    assert_eq!(containers(&docker, &owner).await, 0);
    assert!(!has_network(&docker, &owner).await, "network {owner} was left behind");
}

#[tokio::test]
async fn an_unnamed_server_that_never_starts_leaves_nothing_behind() {
    let owner = format!("nats-unnamed-{}", Uuid::now_v7().simple());
    let docker = docker_client_instance().await.expect("connect to Docker");
    let (_listener, port) = taken_port();
    let failing = tokio::spawn({
        let owner = owner.clone();
        async move {
            TestServer::start(request(&owner).with_mapped_port(port, NATS_CLIENT_PORT.tcp())).await;
        }
    });

    assert!(failing.await.is_err_and(|error| error.is_panic()));
    assert_eq!(
        containers(&docker, &owner).await,
        0,
        "the failed container was left behind"
    );
    assert!(!has_network(&docker, &owner).await, "network {owner} was left behind");
}
