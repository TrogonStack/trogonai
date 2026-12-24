use bollard::API_DEFAULT_VERSION;
use bollard::models::ContainerState;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::adapter::into_provider_error;
use crate::adapter::removal_queue::RemovalQueue;

fn inspected(id: &str, state: ContainerState) -> ContainerInspectResponse {
    ContainerInspectResponse {
        id: Some(id.to_string()),
        state: Some(state),
        ..Default::default()
    }
}

#[test]
fn an_exited_container_is_stopped() -> anyhow::Result<()> {
    let state = ContainerState {
        running: Some(false),
        ..Default::default()
    };
    assert!(stopped("c1", &inspected("c1", state))?);
    Ok(())
}

#[test]
fn a_running_paused_or_restarting_container_is_not_stopped() -> anyhow::Result<()> {
    for state in [
        ContainerState {
            running: Some(true),
            ..Default::default()
        },
        ContainerState {
            running: Some(true),
            paused: Some(true),
            ..Default::default()
        },
        ContainerState {
            running: Some(false),
            restarting: Some(true),
            ..Default::default()
        },
        ContainerState::default(),
    ] {
        assert!(!stopped("c1", &inspected("c1", state))?);
    }
    Ok(())
}

#[test]
fn another_container_identity_is_refused() {
    let state = ContainerState {
        running: Some(false),
        ..Default::default()
    };
    assert!(stopped("c1", &inspected("c2", state)).is_err());
}

/// A client of an engine that answers one request with each of `replies`, in order, then refuses connections.
async fn engine(replies: Vec<(&'static str, String)>) -> anyhow::Result<Docker> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move {
        for (status, body) in replies {
            let (mut stream, _) = listener.accept().await?;
            let mut request = Vec::new();
            let mut chunk = [0; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = stream.read(&mut chunk).await?;
                if read == 0 {
                    break;
                }
                request.extend_from_slice(chunk.get(..read).unwrap_or_default());
            }
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\n\
                 Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).await?;
        }
        std::io::Result::Ok(())
    });
    Ok(Docker::connect_with_http(&endpoint, 5, API_DEFAULT_VERSION)?)
}

/// What Podman 4.9.3 answers for a container it is stopping, whose process is still alive.
fn stopping() -> (&'static str, String) {
    let body = r#"{"Id":"c1","State":{"Status":"stopping","Running":false,"Paused":false,"Restarting":false,"Pid":7}}"#;
    ("200 OK", body.to_owned())
}

fn missing() -> (&'static str, String) {
    ("404 Not Found", r#"{"message":"no such container"}"#.to_owned())
}

async fn removal_wait(docker: &Docker) -> anyhow::Result<()> {
    RemovalQueue::default()
        .wait_until_absent("c1", || absent(docker, "c1"), futures::stream::pending)
        .await
}

#[tokio::test]
async fn a_removal_wait_goes_on_while_podman_reports_the_container_stopping() -> anyhow::Result<()> {
    let docker = engine(vec![stopping(), missing()]).await?;
    removal_wait(&docker).await
}

#[tokio::test]
async fn a_stopping_container_is_not_stopped_yet() -> anyhow::Result<()> {
    let docker = engine(vec![stopping(), missing()]).await?;
    confirm_stopped(&docker, "c1", Duration::from_secs(5)).await?;
    // The engine has no reply left, so the wait used both and did not end at the first.
    assert!(
        docker
            .bounded_inspect_container("c1", None)
            .await
            .is_err_and(|error| !is_missing_container(&error, "c1"))
    );
    Ok(())
}

#[tokio::test]
async fn a_failed_removal_wait_says_why() -> anyhow::Result<()> {
    let docker = engine(vec![(
        "500 Internal Server Error",
        r#"{"message":"storage is locked"}"#.to_owned(),
    )])
    .await?;
    let failure = removal_wait(&docker).await.err().map(into_provider_error);
    let failure = failure
        .map(|error| format!("{:#}", anyhow::Error::new(error)))
        .unwrap_or_default();
    assert!(failure.contains("absence could not be confirmed"), "{failure}");
    assert!(failure.contains("storage is locked"), "{failure}");
    Ok(())
}

#[tokio::test]
async fn a_container_podman_reports_gone_with_a_500_is_confirmed_stopped() -> anyhow::Result<()> {
    let body = r#"{"message":"no container with ID c1 found in database: no such container"}"#;
    let docker = engine(vec![("500 Internal Server Error", body.to_owned())]).await?;
    confirm_stopped(&docker, "c1", Duration::from_secs(5)).await
}
