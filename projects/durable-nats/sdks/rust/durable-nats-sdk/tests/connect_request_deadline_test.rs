use std::time::Duration;

use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::network::Network;
use serde_json::json;
use tokio::io::AsyncWriteExt;

#[tokio::test]
async fn connect_request_timeout_covers_a_stalled_response() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stalled Connect endpoint");
    let address = listener.local_addr().expect("read endpoint address");
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept Connect request");
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = socket.write_all(b"HTTP/1.1 200 OK\r\n\r\n{}").await;
    });

    let network = ConnectNetwork::with_timeout(
        "nats://127.0.0.1:1",
        "deadline-test",
        format!("http://{address}"),
        Duration::from_millis(20),
    );
    let request = json!({
        "kind": "promise.get",
        "head": { "corrId": "corr", "workflow:origin": "deadline-test" },
        "data": { "id": "promise" }
    });

    let error = network
        .send(request.to_string())
        .await
        .expect_err("stalled response must hit the request budget");
    assert!(matches!(error, ClientError::RequestTimeout { millis: 20 }));
    server.await.expect("stalled endpoint task");
}
