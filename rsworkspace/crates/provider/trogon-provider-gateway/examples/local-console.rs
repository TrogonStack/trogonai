//! Single-user development host. The HTTPS Console is a separate process.
//! Compose persists custody and browser bindings. Tests can also run isolated fixtures.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use async_nats::jetstream;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use nkeys::KeyPair;
use rand_core::{OsRng, RngCore};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};
use trogon_nats::test_support::TlsTestServer;
use trogon_secrets_client::TenantAccount;
use trogon_secrets_service::chatgpt::ChatGpt;

#[allow(dead_code)]
#[path = "../src/console/oidc/tests/browser_tests/oauth_tests/local_gateway.rs"]
mod local_gateway;
#[allow(dead_code)]
#[path = "../../../credential/trogon-secrets-service/tests/support/managed_broker.rs"]
mod managed_broker;
#[allow(dead_code)]
#[path = "../src/test_gateway_history.rs"]
mod test_gateway_history;

fn random() -> String {
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

mod local_stack {
    pub(super) fn rotated_access() -> &'static str {
        #[cfg(test)]
        if super::compose() {
            return "simulated-rotated-response";
        }
        static VALUE: std::sync::LazyLock<String> = std::sync::LazyLock::new(super::random);
        &VALUE
    }
}
mod gateway_tests {
    pub(super) const STREAM: &str = concat!(
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r\",\"object\":\"response\",\"status\":\"in_progress\",\"model\":\"gpt-6\",\"output\":[]}}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ready\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\",\"object\":\"response\",\"status\":\"completed\",\"model\":\"gpt-6\",\"output\":[{\"id\":\"m\",\"type\":\"message\",\"role\":\"assistant\",\"status\":\"completed\",\"content\":[{\"type\":\"output_text\",\"text\":\"ready\"}]}],\"usage\":{\"input_tokens\":1,\"output_tokens\":1,\"input_tokens_details\":{\"cached_tokens\":1},\"output_tokens_details\":{\"reasoning_tokens\":1}}}}\n\n"
    );
}
#[path = "local-console/audit.rs"]
mod audit;
#[path = "local-console/auth.rs"]
mod auth;
#[path = "local-console/connection.rs"]
mod connection;
#[path = "local-console/durable.rs"]
mod durable;
#[path = "local-console/host.rs"]
mod host;
#[path = "local-console/identity.rs"]
mod identity;
#[path = "local-console/ledger.rs"]
mod ledger;
#[path = "local-console/model_policy.rs"]
mod model_policy;
#[path = "local-console/owner.rs"]
mod owner;
#[path = "local-console/permissions.rs"]
mod permissions;
#[path = "local-console/service.rs"]
mod service;
#[path = "local-console/storage.rs"]
mod storage;

use auth::{Installation, Pending};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode as Code, Uri, header},
    response::{IntoResponse, Redirect, Response},
    routing::post,
};
use connection::Connection;
use host::{BAD, Binding, DOWN, Form, Host, Reply, Session, Slot};
use local_gateway::{Managed, Provider, bus};
use managed_broker::NativeBrokerFixture;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    io::AsyncWriteExt,
    net::UnixListener,
    process::Command,
    sync::{Mutex, OwnedMutexGuard},
    time::Instant,
};
use trogon_identity_types::SubjectPrincipal;
use trogon_secrets_service::chatgpt::{
    Error, Grant, Registration,
    enrollment::{Account, AccountScope, Intent},
};
use trogon_std::SecretString;
use zeroize::Zeroizing;

fn console() -> PathBuf {
    if compose() {
        return PathBuf::from("/app");
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../tsworkspace/apps/console")
}

async fn listen(home: &Path, port: u16) -> std::io::Result<(UnixListener, PathBuf)> {
    use std::os::unix::fs::PermissionsExt;
    let dir = home.join(".local/share/trogonai/console");
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    bind_socket(dir.join(format!("backend-{port}.sock"))).await
}

async fn bind_socket(path: PathBuf) -> std::io::Result<(UnixListener, PathBuf)> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    if let Ok(meta) = path.symlink_metadata() {
        if !meta.file_type().is_socket()
            || !matches!(tokio::net::UnixStream::connect(&path).await,Err(e) if e.kind()==std::io::ErrorKind::ConnectionRefused)
        {
            return Err(std::io::ErrorKind::AddrInUse.into());
        }
        std::fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    Ok((listener, path))
}

fn compose() -> bool {
    std::env::var("TROGONAI_COMPOSE_DEMO").as_deref() == Ok("1")
}

async fn run() -> Result<(), ()> {
    if !compose() {
        eprintln!("Start the durable local gateway with mise run provider-demo:up.");
        return Err(());
    }
    if std::env::args().nth(1).as_deref() == Some("provision") {
        return storage::provision().await;
    }
    serve(ChatGpt::production().map_err(|_| ())?, false).await
}

async fn serve(provider: ChatGpt, simulated: bool) -> Result<(), ()> {
    if compose() {
        trogon_telemetry::init_embedded(
            trogon_telemetry::ServiceName::TrogonAiLlmGateway,
            &trogon_std::env::SystemEnv,
            std::time::Duration::from_secs(5),
        )
        .map_err(|_| eprintln!("Cannot initialize gateway telemetry."))?;
    }
    let result = run_server(provider, simulated).await;
    if compose() && trogon_telemetry::shutdown_otel().is_err() {
        eprintln!("Gateway telemetry export did not finish during shutdown.");
    }
    result
}

async fn run_server(provider: ChatGpt, simulated: bool) -> Result<(), ()> {
    use trogon_provider_gateway::llm::telemetry::Ingress;
    let port = std::env::var("TROGONAI_LOCAL_CONSOLE_PORT")
        .unwrap_or_else(|_| "8443".into())
        .parse::<u16>()
        .map_err(|_| ())?;
    if port < 1024 {
        return Err(());
    }
    if ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"]
        .iter()
        .any(|name| std::env::var_os(name).is_some())
    {
        eprintln!("Unset HTTP proxy variables before starting local custody.");
        return Err(());
    }
    if !compose()
        && !Command::new("bao")
            .arg("version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .is_ok_and(|status| status.success())
    {
        eprintln!("OpenBao must be available on PATH before connecting an account.");
        return Err(());
    }
    let home = PathBuf::from(std::env::var_os("HOME").ok_or(())?);
    if !compose() {
        auth::metadata(&home, 0, None).await?;
    }
    let (socket, path) = listen(&home, port).await.map_err(|_| ())?;
    let host = Host::start(home, port, provider, simulated).await?;
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).map_err(|_| ())?;
    let shutdown = async move {
        tokio::select! { _=term.recv()=>{}, _=tokio::signal::ctrl_c()=>{} }
    };
    use futures_util::FutureExt as _;
    let shutdown = shutdown.shared();
    let web = axum::serve(socket, Ingress::Console.instrument(host.router())).with_graceful_shutdown(shutdown.clone());
    let result = if compose() {
        let (private, control_path) = owner::listen().await.map_err(|_| ())?;
        let control = axum::serve(private, owner::router(&host)).with_graceful_shutdown(shutdown.clone());
        let (workers, worker_path) = service::listen().await.map_err(|_| ())?;
        let gateway = axum::serve(
            workers,
            Ingress::Worker
                .instrument(service::router(&host))
                .into_make_service_with_connect_info::<service::Peer>(),
        )
        .with_graceful_shutdown(shutdown);
        println!("Local provider backend ready for {}", host.origin);
        let result =
            tokio::try_join!(async { web.await }, async { control.await }, async { gateway.await }).map(|_| ());
        let _ = std::fs::remove_file(worker_path);
        let _ = std::fs::remove_file(control_path);
        result
    } else {
        println!("Local provider backend ready for {}", host.origin);
        web.await
    };
    let _ = std::fs::remove_file(path);
    host.shutdown().await;
    result.map_err(|_| ())
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    std::panic::set_hook(Box::new(|info| {
        if let Some(location) = info.location() {
            eprintln!("Local backend service failed at {location}");
        }
    }));
    trogon_std::tls::install_default_crypto_provider();
    if run().await.is_err() {
        eprintln!("Local backend unavailable. Check the private socket, installation, Docker and OpenBao.");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
#[path = "local-console/tests.rs"]
mod tests;
