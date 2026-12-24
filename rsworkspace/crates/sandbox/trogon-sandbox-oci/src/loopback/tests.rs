use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

#[test]
fn loopback_registries_are_recognized() {
    for ok in [
        "localhost",
        "localhost:5000",
        "oci.localhost:8200",
        "127.0.0.1:5000",
        "127.9.9.9",
        "[::1]:5000",
        "::1",
    ] {
        assert!(is_loopback_registry(ok), "{ok}");
    }
}

#[test]
fn everything_else_is_not_loopback() {
    for bad in [
        "ghcr.io",
        "registry.example.com:5000",
        "10.0.0.5:5000",
        "localhost.evil.com",
        "evillocalhost",
        "0.0.0.0:5000",
    ] {
        assert!(!is_loopback_registry(bad), "{bad}");
    }
}

/// Accepts one connection on 127.0.0.1, answers 200, and reports the Host header it saw.
async fn listener() -> std::io::Result<(u16, tokio::task::JoinHandle<Option<String>>)> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.ok()?;
        let mut buffer = vec![0u8; 4096];
        let read = socket.read(&mut buffer).await.ok()?;
        let request = String::from_utf8_lossy(&buffer[..read]).to_string();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
            .await
            .ok()?;
        request
            .lines()
            .find_map(|line| line.strip_prefix("host: ").or_else(|| line.strip_prefix("Host: ")))
            .map(str::to_owned)
    });
    Ok((port, task))
}

#[tokio::test]
async fn a_pinned_localhost_subdomain_connects_to_the_local_listener() -> Result<(), Box<dyn std::error::Error>> {
    let (port, seen) = listener().await?;
    let registry = format!("trogon-pin-probe.localhost:{port}");
    let client = resolve_localhost_names(reqwest::Client::builder().no_proxy(), &registry).build()?;
    let response = client.get(format!("http://{registry}/v2/")).send().await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(seen.await?.as_deref(), Some(registry.as_str()));
    Ok(())
}
