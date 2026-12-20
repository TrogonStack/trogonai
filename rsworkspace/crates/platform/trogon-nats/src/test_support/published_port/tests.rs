use std::collections::HashMap;
use std::future::pending;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::FutureExt;
use testcontainers_modules::testcontainers::bollard::{API_DEFAULT_VERSION, Docker, models::NetworkSettings};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;

use super::*;

fn binding(host_ip: Option<&str>, host_port: &str) -> PortBinding {
    PortBinding {
        host_ip: host_ip.map(str::to_owned),
        host_port: Some(host_port.to_owned()),
    }
}

fn inspected(binding: PortBinding) -> ContainerInspectResponse {
    ContainerInspectResponse {
        network_settings: Some(NetworkSettings {
            ports: Some(HashMap::from([("9999/tcp".to_owned(), Some(vec![binding]))])),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn a_binding_with_an_empty_host_ip_publishes_the_port() {
    // As rootless Podman 4.9.3 reports a port published without an address.
    let inspected = inspected(binding(Some(""), "39363"));
    assert_eq!(host_port(&reported_bindings(inspected.clone(), 9999)), Some(39363));
    assert_eq!(reported_bindings(inspected, 4222), []);
}

#[test]
fn a_port_is_taken_from_a_binding_that_ipv4_clients_reach() {
    assert_eq!(host_port(&[binding(None, "39363")]), Some(39363));
    assert_eq!(
        host_port(&[binding(Some("::"), "40000"), binding(Some("0.0.0.0"), "39363")]),
        Some(39363)
    );
    assert_eq!(host_port(&[binding(Some("::"), "40000")]), None);
    assert_eq!(host_port(&[binding(Some(""), "")]), None);
}

#[test]
fn a_missing_port_blames_load_only_when_the_engine_reported_no_binding() {
    let none = no_port_failure(9999, Some(&Ok(Vec::new())));
    assert!(none.contains("overloaded"), "{none}");

    let unusable = no_port_failure(9999, Some(&Ok(vec![binding(Some("::"), "40000")])));
    assert!(!unusable.contains("overloaded"), "{unusable}");
    assert!(unusable.contains("\"::\"") && unusable.contains("40000"), "{unusable}");

    let failed = no_port_failure(
        9999,
        Some(&Err(DockerError::DockerResponseServerError {
            status_code: 404,
            message: "no such container".to_owned(),
        })),
    );
    assert!(!failed.contains("overloaded"), "{failed}");
    assert!(failed.contains("no such container"), "{failed}");
}

#[tokio::test]
async fn an_engine_that_never_answers_ends_the_lookup_at_its_budget() {
    let engine = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = engine.local_addr().unwrap();
    // A client as testcontainers builds it: two minutes for a reply.
    let docker = Docker::connect_with_http(&format!("tcp://{address}"), 120, API_DEFAULT_VERSION).unwrap();
    tokio::spawn(async move {
        let (mut connection, _) = engine.accept().await.unwrap();
        let mut request = [0; 1024];
        assert_ne!(connection.read(&mut request).await.unwrap(), 0);
        // The request arrived; nothing is left but waiting, which a paused clock skips.
        tokio::time::pause();
        let _held = (engine, connection);
        pending::<()>().await;
    });

    let started = Instant::now();
    let panic = std::panic::AssertUnwindSafe(find_port(9999, || docker.inspect_container("stalled", None)))
        .catch_unwind()
        .await
        .unwrap_err();

    let waited = started.elapsed();
    assert!(
        (READY_TIMEOUT..READY_TIMEOUT + INSPECT_TIMEOUT).contains(&waited),
        "waited {waited:?}"
    );
    let message = panic.downcast_ref::<String>().unwrap();
    assert!(message.contains("the engine did not answer"), "{message}");
}

#[tokio::test(start_paused = true)]
async fn one_unanswered_inspect_leaves_budget_to_ask_again() {
    let calls = AtomicUsize::new(0);
    let port = find_port(9999, || {
        let first = calls.fetch_add(1, Ordering::Relaxed) == 0;
        async move {
            if first {
                pending::<()>().await;
            }
            Ok(inspected(binding(Some("0.0.0.0"), "39363")))
        }
    })
    .await;

    assert_eq!(port, 39363);
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}
