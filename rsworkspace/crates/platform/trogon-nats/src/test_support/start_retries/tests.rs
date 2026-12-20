use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

const ROOTLESS_DOCKER_COLLISION: &str = "failed to set up container networking: driver failed programming external \
    connectivity on endpoint lifeline: error while calling RootlessKit PortManager.AddPort(): listen tcp4 \
    0.0.0.0:39295: bind: address already in use";

fn start_failure(status_code: u16, message: &str) -> TestcontainersError {
    TestcontainersError::Client(ClientError::StartContainer(BollardError::DockerResponseServerError {
        status_code,
        message: message.to_owned(),
    }))
}

#[test]
fn a_taken_port_is_told_from_other_start_failures() {
    for message in [
        ROOTLESS_DOCKER_COLLISION,
        "rootlessport listen tcp :39295: bind: address already in use",
        "driver failed programming external connectivity: Bind for 0.0.0.0:39295 failed: port is already allocated",
    ] {
        assert!(is_port_collision(&start_failure(500, message)), "{message}");
    }
    assert!(!is_port_collision(&start_failure(500, "OCI runtime create failed")));
    assert!(!is_port_collision(&start_failure(409, "address already in use")));
}

#[test]
fn port_collisions_do_not_use_up_the_retries_of_other_server_errors() {
    let collision = start_failure(500, ROOTLESS_DOCKER_COLLISION);
    let server_error = start_failure(500, "OCI runtime create failed");
    let mut retries = StartRetries::any_server_error();

    for _ in 0..PORT_COLLISION_RETRIES {
        assert_eq!(retries.retry_after(&collision), Some(Duration::ZERO));
    }
    assert_eq!(retries.retry_after(&collision), None);
    assert_eq!(retries.retry_after(&server_error), Some(SERVER_ERROR_PAUSE));
    assert_eq!(retries.retry_after(&server_error), Some(SERVER_ERROR_PAUSE * 2));
    assert_eq!(retries.retry_after(&server_error), None);
    assert_eq!(retries.attempts(), 1 + PORT_COLLISION_RETRIES + SERVER_ERROR_RETRIES);
}

#[test]
fn a_failure_that_would_repeat_is_not_retried() {
    let server_error = start_failure(500, "OCI runtime create failed");
    let client_error = start_failure(409, "address already in use");

    assert_eq!(StartRetries::any_server_error().retry_after(&client_error), None);
    assert_eq!(StartRetries::port_collisions_only().retry_after(&server_error), None);
}

#[tokio::test]
async fn a_start_that_never_gets_a_free_port_says_how_many_attempts_it_made() {
    let calls = AtomicU32::new(0);

    let error = start_with_retries("start a container", || {
        calls.fetch_add(1, Ordering::Relaxed);
        std::future::ready(Err::<(), _>(start_failure(500, ROOTLESS_DOCKER_COLLISION)))
    })
    .await
    .expect_err("every port is taken");

    assert_eq!(calls.load(Ordering::Relaxed), 1 + PORT_COLLISION_RETRIES);
    assert!(is_port_collision(&error.source));
    assert_eq!(
        error.to_string(),
        format!("start test container (attempts made: 10): {}", error.source)
    );
}
