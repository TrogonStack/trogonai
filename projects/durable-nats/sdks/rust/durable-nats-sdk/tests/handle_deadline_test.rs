use std::future::pending;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::{Network, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use futures::Stream;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::time::{self, Instant};

#[derive(Clone, Copy)]
enum HeldListener {
    Subscribe,
    Register,
}

struct HeldListenerNetwork {
    inner: LocalNetwork,
    held: HeldListener,
    entered: AtomicBool,
}

#[async_trait::async_trait]
impl Network for HeldListenerNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: Value = serde_json::from_str(&request_json)?;
        if matches!(self.held, HeldListener::Register)
            && request["kind"] == "promise.register_listener"
        {
            self.entered.store(true, Ordering::SeqCst);
            return pending().await;
        }
        self.inner.send(request_json).await
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        if matches!(self.held, HeldListener::Subscribe) {
            self.entered.store(true, Ordering::SeqCst);
            return pending().await;
        }
        self.inner.subscribe(subject).await
    }

    fn new_inbox(&self) -> String {
        self.inner.new_inbox()
    }
}

async fn assert_poll_completes_while_listener_is_held(held: HeldListener) {
    let network = Arc::new(HeldListenerNetwork {
        inner: LocalNetwork::new(),
        held,
        entered: AtomicBool::new(false),
    });
    let promises = PromiseClient::new(Arc::new(Transport::new(network.clone(), "held-listener")));
    let (promise, handle) = promises
        .create(CreateOptions::new("settled-root", i64::MAX).tag("workflow:external", "true"))
        .await
        .unwrap();
    promises
        .resolve(&promise.id, codec::encode(&42).unwrap())
        .await
        .unwrap();

    let result = time::timeout(Duration::from_secs(1), handle.await_result()).await;
    assert!(network.entered.load(Ordering::SeqCst));
    let value = result
        .expect("authoritative read must complete while optional listener setup is held")
        .unwrap();
    assert_eq!(codec::decode::<i32>(&value).unwrap(), Some(42));
}

#[tokio::test(start_paused = true)]
async fn hung_subscription_does_not_block_a_readable_result() {
    assert_poll_completes_while_listener_is_held(HeldListener::Subscribe).await;
}

#[tokio::test(start_paused = true)]
async fn hung_listener_registration_does_not_block_a_readable_result() {
    assert_poll_completes_while_listener_is_held(HeldListener::Register).await;
}

async fn read_request(listener: &TcpListener, method: &str) -> TcpStream {
    let (socket, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(
        line.trim_end(),
        format!("POST /durable_nats.v1.PromiseService/{method} HTTP/1.1")
    );
    let mut content_length = None;
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = Some(value.trim().parse().unwrap());
            }
        }
    }
    let mut body = vec![0; content_length.unwrap()];
    reader.read_exact(&mut body).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["id"],
        "stalled-read"
    );
    reader.into_inner()
}

#[tokio::test]
async fn stalled_connect_read_ends_at_the_handle_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (read_started, read_seen) = oneshot::channel();
    let (release, release_body) = oneshot::channel();
    let server = tokio::spawn(async move {
        let mut create = read_request(&listener, "Create").await;
        let response = json!({"promise": {
            "id": "stalled-read", "state": "pending", "param": {}, "value": {},
            "tags": {}, "timeoutAt": "60000", "createdAt": "1000",
        }})
        .to_string();
        create.write_all(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len(),
        ).as_bytes()).await.unwrap();
        drop(create);

        let mut get = read_request(&listener, "Get").await;
        get.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{",
        )
        .await
        .unwrap();
        read_started.send(()).unwrap();
        release_body.await.unwrap();
    });
    let client = Client::connect(ClientConfig::new(
        "nats://127.0.0.1:invalid",
        format!("http://{address}"),
    ))
    .await
    .unwrap();
    let (_, handle) = time::timeout(
        Duration::from_secs(2),
        client
            .promises()
            .create(CreateOptions::new("stalled-read", 60_000)),
    )
    .await
    .expect("Connect create completed before the fault")
    .unwrap();
    let started = Instant::now();
    let mut awaiting_result = tokio::spawn(handle.await_result());
    time::timeout(Duration::from_secs(2), read_seen)
        .await
        .expect("Connect result read reached the held response body")
        .unwrap();

    time::pause();
    let budget = Duration::from_secs(300);
    time::advance(budget - started.elapsed() - Duration::from_secs(1)).await;
    let finished_early = awaiting_result.is_finished();
    time::advance(Duration::from_secs(2)).await;
    let result = time::timeout(Duration::from_secs(1), &mut awaiting_result).await;
    awaiting_result.abort();
    release.send(()).unwrap();
    server.await.unwrap();

    assert!(
        !finished_early,
        "the read stalled throughout the wait budget"
    );
    let result = result
        .expect("stalled result read must be bounded by the Handle deadline")
        .unwrap();
    assert!(
        matches!(result, Err(ClientError::AwaitTimeout)),
        "got {result:?}"
    );
}
