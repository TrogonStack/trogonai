use trogon_nats::test_support::JetStreamTestServer;

pub async fn start() -> (JetStreamTestServer, async_nats::Client) {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    (server, client)
}
