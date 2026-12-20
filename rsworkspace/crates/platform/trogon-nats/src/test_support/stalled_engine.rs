//! An engine that accepts a request and never answers it.

use std::future::pending;

use testcontainers_modules::testcontainers::bollard::{API_DEFAULT_VERSION, Docker};
use tokio::io::AsyncReadExt as _;
use tokio::net::TcpListener;

/// A client of such an engine, as testcontainers builds it: two minutes for a reply. The clock pauses once the
/// request arrives, so a test skips the wait.
pub(super) async fn stalled_engine() -> Docker {
    let engine = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = engine.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut connection, _) = engine.accept().await.unwrap();
        let mut request = [0; 1024];
        assert_ne!(connection.read(&mut request).await.unwrap(), 0);
        tokio::time::pause();
        let _held = (engine, connection);
        pending::<()>().await;
    });
    Docker::connect_with_http(&format!("tcp://{address}"), 120, API_DEFAULT_VERSION).unwrap()
}
