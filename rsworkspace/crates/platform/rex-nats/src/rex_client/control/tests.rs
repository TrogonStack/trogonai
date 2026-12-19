use super::*;

#[tokio::test]
async fn dropping_the_last_client_interrupts_a_pending_control_write() {
    let client = RexControlClient::new(RexEndpoint {
        socket_path: "unused.sock".into(),
        api_revision: 31,
        api_min_revision: 31,
    });
    let shutdown = Arc::downgrade(&client.shutdown);
    let (started, pending) = oneshot::channel();
    let blocked = async {
        started.send(()).expect("signal pending write");
        std::future::pending::<Result<(), SocketError>>().await
    };
    let task =
        tokio::spawn(async move { write_control(blocked, Instant::now() + Duration::from_secs(30), &shutdown).await });
    pending.await.expect("the write was polled");
    drop(client);
    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("write did not stop")
        .expect("writer task");
    assert_eq!(result, Err(CLIENT_DROPPED.to_owned()));
}
