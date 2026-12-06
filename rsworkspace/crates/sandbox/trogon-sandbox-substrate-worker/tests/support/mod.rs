//! What the binary tests share: a control plane that refuses every call, and the arguments the worker binary needs.

#![allow(dead_code, reason = "shared test support; each binary uses a subset")]

use tokio::process::Command;
use tonic::service::Routes;
use tonic::transport::Server;

pub type Boxed<T> = Result<T, Box<dyn std::error::Error>>;

/// A control plane with no services: every call is refused, so recovery logs and the worker starts with an empty
/// active map. Returns its endpoint and the task serving it.
pub fn control_plane() -> Boxed<(String, tokio::task::JoinHandle<()>)> {
    let address = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let task = tokio::spawn(async move {
        let _ = Server::builder().add_routes(Routes::default()).serve(address).await;
    });
    Ok((format!("http://{address}"), task))
}

/// The worker binary on `nats` against `control`.
pub fn worker(nats: &str, control: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-sandbox-substrate-worker"));
    command.args([
        "--nats-url",
        nats,
        "--ate-api-endpoint",
        control,
        "--allow-insecure-router",
        "--agent-image",
        "registry.example/agent@sha256:0000000000000000000000000000000000000000000000000000000000000000",
        "--metrics-addr",
        "127.0.0.1:0",
    ]);
    command
}
