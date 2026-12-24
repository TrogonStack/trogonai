//! A real NATS server is stopped before the host closes its connection: the
//! close must return within its limit instead of waiting for a reconnect.

use super::*;
use trogon_nats::test_support::RestartableTestServer;

#[tokio::test]
async fn close_nats_returns_within_the_limit_when_the_server_is_gone() {
    let server = RestartableTestServer::start().await;
    let client = async_nats::ConnectOptions::new()
        .reconnect_delay_callback(|_| Duration::from_millis(100))
        .connect(server.address())
        .await
        .expect("connect to NATS");
    server.stop().await;

    let limit = Duration::from_millis(500);
    tokio::time::timeout(limit * 4, close_nats(client, limit))
        .await
        .expect("close_nats must give up on its own");
}
