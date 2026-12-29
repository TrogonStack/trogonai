use clap::Parser;
use tokio::net::TcpListener;

use super::{Options, response_is_healthy, run};

fn parse(args: &[&str]) -> Result<Options, clap::Error> {
    Options::try_parse_from(std::iter::once("check").chain(args.iter().copied()))
}

#[test]
fn invalid_arguments_are_rejected() {
    assert!(parse(&[]).is_err());
    assert!(parse(&["--listen"]).is_err());
    assert!(parse(&["--listen", "not-an-address"]).is_err());
    assert!(parse(&["--listen", "127.0.0.1:8187", "--tenant", "demo"]).is_err());
}

#[test]
fn healthy_response_requires_empty_200() {
    assert!(response_is_healthy("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"));
    assert!(response_is_healthy("HTTP/1.0 200 OK\r\n\r\n"));
    assert!(!response_is_healthy("HTTP/1.1 200 OK\r\n\r\nready"));
    assert!(!response_is_healthy("HTTP/1.1 503 Service Unavailable\r\n\r\n"));
    assert!(!response_is_healthy("HTTP/1.1 200 OK\r\n"));
}

#[tokio::test]
async fn non_loopback_and_ephemeral_ports_are_rejected() -> anyhow::Result<()> {
    let remote = parse(&["--listen", "1.2.3.4:8187"])?;
    assert!(run(remote).await.is_err_and(|err| err.to_string().contains("loopback")));
    let ephemeral = parse(&["--listen", "127.0.0.1:0"])?;
    assert!(
        run(ephemeral)
            .await
            .is_err_and(|err| err.to_string().contains("explicit port"))
    );
    Ok(())
}

#[tokio::test]
async fn wrong_port_fails_without_touching_auth_or_storage() -> anyhow::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    drop(listener);
    let listen = format!("127.0.0.1:{port}");
    let options = parse(&["--listen", &listen])?;
    assert!(run(options).await.is_err());
    Ok(())
}

#[tokio::test]
async fn healthy_response_passes_for_a_serving_listener() -> anyhow::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move { axum::serve(listener, crate::console::status_routes()).await });
    let result = run(parse(&["--listen", &address.to_string()])?).await;
    server.abort();
    result
}
