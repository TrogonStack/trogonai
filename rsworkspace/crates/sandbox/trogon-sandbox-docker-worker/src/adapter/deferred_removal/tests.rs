use bollard::API_DEFAULT_VERSION;
use bollard::models::ContainerState;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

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

/// Answers one request the way Podman does for a container removed while the request was running.
async fn answer_as_removed_mid_request(listener: TcpListener, container: &str) -> std::io::Result<()> {
    let body = format!(r#"{{"message":"no container with ID {container} found in database: no such container"}}"#);
    let reply = format!(
        "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nConnection: close\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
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
    stream.write_all(reply.as_bytes()).await
}

#[tokio::test]
async fn a_container_podman_reports_gone_with_a_500_is_confirmed_stopped() -> anyhow::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let docker = Docker::connect_with_http(&endpoint, 5, API_DEFAULT_VERSION)?;
    let api = tokio::spawn(answer_as_removed_mid_request(listener, "c1"));

    confirm_stopped(&docker, "c1", Duration::from_secs(5)).await?;

    api.await??;
    Ok(())
}
