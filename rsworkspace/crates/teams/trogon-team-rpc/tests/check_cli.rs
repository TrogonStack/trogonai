use std::{net::SocketAddr, process::Stdio, time::Duration};

use axum::{Router, http::StatusCode, routing::get};
use tokio::{net::TcpListener, process::Command, time::timeout};

async fn check(address: SocketAddr) -> anyhow::Result<bool> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-team-rpc"));
    command
        .args(["check", "--listen", &address.to_string()])
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(timeout(Duration::from_secs(10), command.status()).await??.success())
}

#[tokio::test]
async fn binary_check_covers_healthy_wrong_port_and_invalid_listen() -> anyhow::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = Router::new().route("/-/liveness", get(|| async { StatusCode::OK }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    assert!(check(address).await?);
    server.abort();
    let _ = server.await;
    assert!(!check(address).await?);
    assert!(!check("0.0.0.0:8187".parse()?).await?);
    Ok(())
}

#[tokio::test]
async fn packaged_host_lists_tool_permissions_on_the_default_stack() -> anyhow::Result<()> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-team-rpc"));
    command
        .arg("--help")
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::null());
    let output = timeout(Duration::from_secs(10), command.output()).await??;
    assert!(output.status.success(), "host failed to start: {}", output.status);
    assert!(std::str::from_utf8(&output.stdout)?.contains("--session-tool-permissions"));
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn host_starts_with_four_mib_of_stack() -> anyhow::Result<()> {
    // Leave headroom for the runtime, environment and platform-specific frames.
    let mut command = Command::new("/bin/sh");
    command
        .args([
            "-c",
            r#"ulimit -s 4096 && exec "$1" --help"#,
            "check-host",
            env!("CARGO_BIN_EXE_trogon-team-rpc"),
        ])
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let status = timeout(Duration::from_secs(10), command.status()).await??;
    assert!(status.success(), "host failed on a bounded stack: {status}");
    Ok(())
}
