use std::sync::atomic::{AtomicU32, Ordering};

use testcontainers_modules::nats::{Nats, NatsServerCmd};
use testcontainers_modules::testcontainers::{
    ContainerRequest, ImageExt,
    bollard::{
        Docker,
        errors::Error as BollardError,
        models::{ContainerCreateBody, HostConfig, NetworkCreateRequest},
        query_parameters::{CreateContainerOptions, RemoveContainerOptions},
    },
    core::{IntoContainerPort, client::docker_client_instance},
};
use uuid::Uuid;

use super::super::{ClientCertificates, NATS_CLIENT_PORT, NATS_IMAGE_TAG, TestServer, TlsTestServer, image};
use super::start_or_remove;

/// Marks the containers one test asked for, since an unnamed server has nothing else to find them by.
const OWNER: &str = "org.trogonai.test-owner";

fn request(owner: &str) -> ContainerRequest<Nats> {
    image(&NatsServerCmd::default())
        .with_network(owner)
        .with_label(OWNER, owner)
}

/// Starts a container that holds a host port for as long as it lives, so publishing another container on that port
/// collides. A host listener alone is not enough on every engine: some desktop engines let a published port shadow
/// a process outside Docker, while Docker still refuses a port another container already published.
pub(in crate::test_support) async fn taken_port() -> (TestServer, u16) {
    let holder = TestServer::start_retrying(|| image(&NatsServerCmd::default())).await;
    let port = super::super::published_port(&holder.container, NATS_CLIENT_PORT).await;
    (holder, port)
}

async fn containers(docker: &Docker, owner: &str) -> usize {
    super::containers_where(docker, "label", &format!("{OWNER}={owner}"))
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
    let (_holder, port) = taken_port().await;
    let attempts = AtomicU32::new(0);

    let server = TestServer::start_retrying(|| match attempts.fetch_add(1, Ordering::Relaxed) {
        0 => request(&owner).with_mapped_port(port, NATS_CLIENT_PORT.tcp()),
        _ => request(&owner),
    })
    .await;

    // At least: the port the daemon picks for the second attempt can be taken too.
    assert!(attempts.load(Ordering::Relaxed) >= 2);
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
    let (_holder, port) = taken_port().await;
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

#[tokio::test]
async fn a_network_another_start_has_joined_survives_a_failed_start() {
    let owner = format!("nats-unnamed-{}", Uuid::now_v7().simple());
    let docker = docker_client_instance().await.expect("connect to Docker");
    // Pulls the image the other start's container is created from.
    drop(TestServer::start_retrying(|| image(&NatsServerCmd::default())).await);

    let mut joined = None;
    let started: Result<(), ()> = start_or_remove(request(&owner), |_| async {
        // Another start makes the network after this one saw it missing, and has not started its container yet.
        let network = NetworkCreateRequest {
            name: owner.clone(),
            ..Default::default()
        };
        docker.create_network(network).await.expect("create network");
        let body = ContainerCreateBody {
            image: Some(format!("nats:{NATS_IMAGE_TAG}")),
            host_config: Some(HostConfig {
                network_mode: Some(owner.clone()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let created = docker.create_container(None::<CreateContainerOptions>, body).await;
        joined = Some(created.expect("create container").id);
        Err(())
    })
    .await;
    let survived = has_network(&docker, &owner).await;

    let joined = joined.expect("the other start's container");
    docker
        .remove_container(&joined, None::<RemoveContainerOptions>)
        .await
        .expect("remove container");
    if survived {
        docker.remove_network(&owner).await.expect("remove network");
    }
    assert!(started.is_err());
    assert!(survived, "network {owner} was removed from under another start");
}

#[tokio::test]
async fn the_tls_server_retries_a_failed_start() {
    let (_holder, port) = taken_port().await;
    let attempts = AtomicU32::new(0);

    let server = TlsTestServer::start_shaped(ClientCertificates::NotRequested, &[], None, |request| {
        // The first attempt publishes on a host port that is taken, which Docker refuses with a server error.
        match attempts.fetch_add(1, Ordering::Relaxed) {
            0 => request.with_mapped_port(port, NATS_CLIENT_PORT.tcp()),
            _ => request,
        }
    })
    .await;

    // At least: the port the daemon picks for the second attempt can be taken too.
    assert!(attempts.load(Ordering::Relaxed) >= 2);
    drop(server);
}
