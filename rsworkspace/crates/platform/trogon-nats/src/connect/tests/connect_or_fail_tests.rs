use std::time::Duration;

use async_nats::connection::State;

use crate::test_support::RestartableTestServer;
use crate::{ConnectError, NatsAuth, NatsConfig, NatsTls, connect_or_fail};

/// Long enough for the client to give up more than once on the stopped server,
/// so a connection that redials only once per server would have closed for good.
const DOWNTIME: Duration = Duration::from_secs(7);

#[tokio::test]
async fn an_unreachable_server_fails_the_first_connection() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("free port");
    let address = listener.local_addr().expect("bound address");
    drop(listener);
    let config = NatsConfig::new(vec![format!("nats://{address}")], NatsAuth::None).with_tls(NatsTls::Disabled);

    let error = connect_or_fail(&config, Duration::from_secs(1))
        .await
        .expect_err("connected to nothing");

    assert!(matches!(error, ConnectError::ConnectionFailed { .. }));
}

#[tokio::test]
async fn a_made_connection_keeps_reconnecting_until_the_server_is_back() {
    let server = RestartableTestServer::start().await;
    let config =
        NatsConfig::new(vec![format!("nats://{}", server.address())], NatsAuth::None).with_tls(NatsTls::Disabled);
    let client = connect_or_fail(&config, Duration::from_secs(1))
        .await
        .expect("first connection");

    server.stop().await;
    tokio::time::sleep(DOWNTIME).await;
    server.restart().await;

    tokio::time::timeout(Duration::from_secs(30), async {
        while client.connection_state() != State::Connected {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("reconnected after the server came back");
    client.flush().await.expect("flush after reconnecting");
}
